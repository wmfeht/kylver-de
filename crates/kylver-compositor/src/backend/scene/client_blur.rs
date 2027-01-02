// SPDX-License-Identifier: MIT

use std::collections::HashSet;

use kylver_core::Rect;
use kylver_gpu::{BackdropBlurRegion, BackdropCacheKey, SceneItem};
use smithay::{
    desktop::PopupManager,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{IsAlive, Logical, Point},
};

use crate::{
    background_effect::{coalesce_rects_to_cap, surface_blur_rects_and_id},
    state::KylverState,
    xwayland::ManagedWindow,
};

use super::{
    backdrop::{
        BackdropFingerprintCaches, BackdropFingerprintTarget, PlannedPanelBackdrop,
        compute_panel_backdrop_fingerprint, compute_panel_logical_halo_rect,
        panel_backdrop_logical_bounds,
    },
    layer_surfaces::{
        NON_OVERLAY_LAYER_LEVELS, OVERLAY_LAYER_LEVELS, collect_layer_popups_back_to_front,
        top_chrome_placement,
    },
    quads::{
        SurfaceQuadLayout, collect_surface_tree_back_to_front, resolve_surface_logical_draw_size,
        snap_coord_to_physical_grid,
    },
    render_backdrop::PanelLayerPlanCtx,
    types::{
        ResolvedSurfaceBuffer, SyncedSurfaceBuffers, client_backdrop_panel_id,
        is_client_backdrop_panel_id,
    },
    window_layout::OrderedVisibleWindow,
};

pub(super) const MAX_CLIENT_BLUR_RECTS_PER_SURFACE: usize = 16;
pub(super) const MAX_CLIENT_BLUR_REGIONS_PER_BATCH: usize = 16;
pub(super) const MAX_GLOBAL_CLIENT_BLUR_REGIONS: usize = 64;

#[derive(Debug, Clone, Copy)]
pub(super) struct ClientBlurPlan {
    pub(super) panel_id: u64,
    pub(super) region_index: u32,
    pub(super) blur_region: BackdropBlurRegion,
}

fn maybe_snap_coord(coord: f32, px_per_logical: f32, snap: bool) -> f32 {
    if snap {
        snap_coord_to_physical_grid(coord, px_per_logical)
    } else {
        coord
    }
}

fn clip_rect(rect: Rect, clip: Rect) -> Option<Rect> {
    if rect.width <= 0.0 || rect.height <= 0.0 || clip.width <= 0.0 || clip.height <= 0.0 {
        return None;
    }
    let x0 = rect.x.max(clip.x);
    let y0 = rect.y.max(clip.y);
    let x1 = (rect.x + rect.width).min(clip.x + clip.width);
    let y1 = (rect.y + rect.height).min(clip.y + clip.height);
    (x1 > x0 && y1 > y0).then_some(Rect::new(x0, y0, x1 - x0, y1 - y0))
}

pub(super) fn clip_corner_radii_to_parent(
    child: Rect,
    parent: Rect,
    parent_radii: [f32; 4],
) -> [f32; 4] {
    if parent_radii.iter().all(|&r| r <= 0.0) {
        return [0.0; 4];
    }
    let dl = (child.x - parent.x).max(0.0);
    let dt = (child.y - parent.y).max(0.0);
    let dr = ((parent.x + parent.width) - (child.x + child.width)).max(0.0);
    let db = ((parent.y + parent.height) - (child.y + child.height)).max(0.0);
    let max_half = (child.width.min(child.height) * 0.5).max(0.0);
    let corner = |r: f32, dx: f32, dy: f32| {
        if r <= 0.0 || dx >= r || dy >= r {
            0.0
        } else {
            (r - dx.max(dy)).max(0.0).min(max_half)
        }
    };
    [
        corner(parent_radii[0], dl, dt),
        corner(parent_radii[1], dr, dt),
        corner(parent_radii[2], dr, db),
        corner(parent_radii[3], dl, db),
    ]
}

fn make_client_blur_region(
    rect: Rect,
    corner_radii_px: [f32; 4],
    blur_px: u32,
) -> BackdropBlurRegion {
    BackdropBlurRegion {
        rect,
        corner_radii_px,
        blur_px,
        opacity_u8: 0,
        tint_rgba: [0.0; 4],
        shadow_radius_px: 0.0,
        shadow_offset: [0.0, 0.0],
        shadow_color: [0.0; 4],
    }
}

pub(super) fn surface_client_blur_plans(
    surface: &WlSurface,
    surface_size: (i32, i32),
    blur_px: u32,
    map_rect: impl Fn(Rect) -> Option<(Rect, [f32; 4])>,
) -> Vec<ClientBlurPlan> {
    if blur_px == 0 {
        return Vec::new();
    }
    let Some((effect_id, local_rects)) = surface_blur_rects_and_id(surface, surface_size) else {
        return Vec::new();
    };
    let panel_id = client_backdrop_panel_id(effect_id);
    let bounded_rects = coalesce_rects_to_cap(&local_rects, MAX_CLIENT_BLUR_RECTS_PER_SURFACE);
    bounded_rects
        .into_iter()
        .filter_map(map_rect)
        .enumerate()
        .map(|(idx, (rect, radii))| ClientBlurPlan {
            panel_id,
            region_index: idx as u32,
            blur_region: make_client_blur_region(rect, radii, blur_px),
        })
        .collect()
}

pub(super) fn window_node_client_blur_plans(
    surface: &WlSurface,
    is_root: bool,
    sub_offset: Point<i32, Logical>,
    layout: &SurfaceQuadLayout<'_>,
    resolved: &ResolvedSurfaceBuffer,
    blur_px: u32,
) -> Vec<ClientBlurPlan> {
    if blur_px == 0 || !layout.pose.is_identity_transform() {
        return Vec::new();
    }
    let (eff_w, eff_h, native_x, native_y) =
        resolve_surface_logical_draw_size(resolved, layout.px_per_logical, layout.snap_pixel_grid);
    let sx = eff_w / resolved.surface_size.0.max(1) as f32;
    let sy = eff_h / resolved.surface_size.1.max(1) as f32;
    let (base_x, base_y) = if is_root {
        let eff_geo = (
            maybe_snap_coord(
                layout.geo_offset.x as f32,
                layout.px_per_logical.0,
                native_x,
            ),
            maybe_snap_coord(
                layout.geo_offset.y as f32,
                layout.px_per_logical.1,
                native_y,
            ),
        );
        let eff_anchor = (
            maybe_snap_coord(
                layout.anchor_offset.0,
                layout.px_per_logical.0,
                layout.snap_pixel_grid,
            ),
            maybe_snap_coord(
                layout.anchor_offset.1,
                layout.px_per_logical.1,
                layout.snap_pixel_grid,
            ),
        );
        (
            layout.content_rect.x + eff_anchor.0 - eff_geo.0,
            layout.content_rect.y + eff_anchor.1 - eff_geo.1,
        )
    } else {
        let rel_x = layout.anchor_offset.0 + (sub_offset.x - layout.geo_offset.x) as f32;
        let rel_y = layout.anchor_offset.1 + (sub_offset.y - layout.geo_offset.y) as f32;
        (
            layout.content_rect.x
                + maybe_snap_coord(rel_x, layout.px_per_logical.0, layout.snap_pixel_grid),
            layout.content_rect.y
                + maybe_snap_coord(rel_y, layout.px_per_logical.1, layout.snap_pixel_grid),
        )
    };
    surface_client_blur_plans(surface, resolved.surface_size, blur_px, |r| {
        let mapped = Rect::new(
            base_x + r.x * sx,
            base_y + r.y * sy,
            r.width * sx,
            r.height * sy,
        );
        let clipped = clip_rect(mapped, layout.clipped_content_rect)?;
        let radii =
            clip_corner_radii_to_parent(clipped, layout.content_rect, layout.content_radii_px);
        Some((clipped, radii))
    })
}

pub(super) fn rect_surface_client_blur_plans(
    surface: &WlSurface,
    resolved: &ResolvedSurfaceBuffer,
    draw_rect: Rect,
    blur_px: u32,
) -> Vec<ClientBlurPlan> {
    let sx = draw_rect.width / resolved.surface_size.0.max(1) as f32;
    let sy = draw_rect.height / resolved.surface_size.1.max(1) as f32;
    surface_client_blur_plans(surface, resolved.surface_size, blur_px, |r| {
        Some((
            Rect::new(
                draw_rect.x + r.x * sx,
                draw_rect.y + r.y * sy,
                r.width * sx,
                r.height * sy,
            ),
            [0.0; 4],
        ))
    })
}

pub(super) fn push_planned_client_backdrops(
    backdrop_ctx: &PanelLayerPlanCtx<'_>,
    plans: &[ClientBlurPlan],
    prior_items: &[SceneItem<'_>],
    planned_backdrops: &mut Vec<PlannedPanelBackdrop>,
) {
    if plans.is_empty() {
        return;
    }
    let geom = &backdrop_ctx.geometry;
    let insert_before_item = prior_items.len();
    let batch_start = planned_backdrops.len();
    let caches = BackdropFingerprintCaches {
        dmabuf_cache: &backdrop_ctx.host.dmabuf_cache,
        shm_cache: &backdrop_ctx.host.shm_cache,
        buffer_commit_revs: &backdrop_ctx.host.buffer_commit_revs,
        wallpaper_slots: backdrop_ctx
            .host
            .wallpapers
            .slots(kylver_core::OutputId(backdrop_ctx.output_id_raw)),
        cursor_generation: backdrop_ctx.host.cursor_generation,
        panel_host: backdrop_ctx.panel_host,
        deco_external_gens: backdrop_ctx.deco_external_gens,
        deco_content_revs: &backdrop_ctx.host.deco_content_revs,
        panel_specs: backdrop_ctx.panel_specs,
    };
    let existing_client_backdrops = planned_backdrops
        .iter()
        .filter(|b| is_client_backdrop_panel_id(b.cache_key.panel_id))
        .count();
    let global_remaining = MAX_GLOBAL_CLIENT_BLUR_REGIONS.saturating_sub(existing_client_backdrops);
    let budget = global_remaining.min(MAX_CLIENT_BLUR_REGIONS_PER_BATCH);
    if budget == 0 {
        return;
    }
    for plan in plans.iter().take(budget) {
        let cache_key = BackdropCacheKey::with_region(
            backdrop_ctx.cache_output_id,
            plan.panel_id,
            plan.region_index,
        );
        let phys_region = plan.blur_region.to_physical_transformed(
            geom.src_logical_size,
            geom.scene_phys_size,
            geom.scene_scale,
            geom.scene_transform,
        );
        let logical_halo_rect =
            compute_panel_logical_halo_rect(&plan.blur_region, phys_region.blur_px, geom);
        let target = BackdropFingerprintTarget {
            phys_region: &phys_region,
            logical_halo_rect,
            prior_items,
            prior_backdrops: &planned_backdrops[..batch_start],
        };
        let fingerprint = compute_panel_backdrop_fingerprint(geom, &target, &caches);
        let cached_hit = backdrop_ctx.host.backdrop_blur.lookup_cached_backdrop(
            cache_key,
            geom.target_format,
            geom.scene_phys_size,
            &phys_region,
            fingerprint,
        );
        planned_backdrops.push(PlannedPanelBackdrop {
            insert_before_item,
            cache_key,
            phys_region,
            logical_output_bounds: panel_backdrop_logical_bounds(&plan.blur_region),
            fingerprint,
            cached_hit,
        });
    }
}

fn insert_surface_keys(
    active_keys: &mut HashSet<BackdropCacheKey>,
    output_id_raw: u32,
    surface: &WlSurface,
    surface_size: (i32, i32),
) {
    let Some((effect_id, rects)) = surface_blur_rects_and_id(surface, surface_size) else {
        return;
    };
    let panel_id = client_backdrop_panel_id(effect_id);
    let count = rects.len().min(MAX_CLIENT_BLUR_RECTS_PER_SURFACE);
    for idx in 0..count {
        active_keys.insert(BackdropCacheKey::with_region(
            output_id_raw,
            panel_id,
            idx as u32,
        ));
    }
}

fn node_effective_opacity(base_opacity: f32, surface: &WlSurface, apply_alpha_mod: bool) -> f32 {
    if !apply_alpha_mod {
        return base_opacity;
    }
    crate::alpha_modifier::multiply_opacity(
        base_opacity,
        crate::alpha_modifier::surface_alpha_multiplier(surface),
    )
}

fn insert_window_client_keys(
    active_keys: &mut HashSet<BackdropCacheKey>,
    output_id_raw: u32,
    state: &KylverState,
    synced: &SyncedSurfaceBuffers,
    item: &OrderedVisibleWindow,
    overview_active: bool,
) {
    let Some(ManagedWindow::Wayland(toplevel)) = state.windows.get(&item.id) else {
        return;
    };
    let wl_surface = toplevel.wl_surface();
    let effective_opacity = item.transparency.combined_opacity(item.pose.opacity);
    let override_client_alpha = item.transparency.overrides_client_alpha_modifier();
    let root_eligible = !item.in_overview
        && !item.compositor_blur_overrides_client
        && item.pose.is_identity_transform()
        && effective_opacity > 0.01;
    if root_eligible {
        for (surf, _) in collect_surface_tree_back_to_front(wl_surface, (0, 0)) {
            if node_effective_opacity(effective_opacity, &surf, !override_client_alpha) <= 0.01 {
                continue;
            }
            if let Some(resolved) = synced.get(&surf) {
                insert_surface_keys(active_keys, output_id_raw, &surf, resolved.surface_size);
            }
        }
    }
    if overview_active || item.outgoing || item.pose.opacity <= 0.01 {
        return;
    }
    for (popup, _) in PopupManager::popups_for_surface(wl_surface) {
        let popup_wl = popup.wl_surface();
        if !popup_wl.alive() {
            continue;
        }
        for (surf, _) in collect_surface_tree_back_to_front(popup_wl, (0, 0)) {
            if node_effective_opacity(item.pose.opacity, &surf, true) <= 0.01 {
                continue;
            }
            if let Some(resolved) = synced.get(&surf) {
                insert_surface_keys(active_keys, output_id_raw, &surf, resolved.surface_size);
            }
        }
    }
}

fn insert_layer_client_keys(
    active_keys: &mut HashSet<BackdropCacheKey>,
    output_id_raw: u32,
    state: &KylverState,
    synced: &SyncedSurfaceBuffers,
    scene_output_id: kylver_core::OutputId,
    (has_fullscreen, overview_active): (bool, bool),
) {
    if state.core.is_locked() {
        return;
    }
    let (top_behind, top_above) = top_chrome_placement(
        false,
        has_fullscreen,
        overview_active,
        state.overview_show_top_chrome(),
    );
    let include_top = top_behind || top_above;
    for record in state
        .layer_shell
        .mapped_surfaces_for_output(scene_output_id)
    {
        if !record.wl_surface.alive() {
            continue;
        }
        if record.current.layer == kylver_core::LayerLevel::Top && !include_top {
            continue;
        }
        for (surf, _) in collect_surface_tree_back_to_front(&record.wl_surface, (0, 0)) {
            if node_effective_opacity(1.0, &surf, true) <= 0.01 {
                continue;
            }
            if let Some(resolved) = synced.get(&surf) {
                insert_surface_keys(active_keys, output_id_raw, &surf, resolved.surface_size);
            }
        }
    }
    let mut layer_groups = Vec::with_capacity(2);
    if include_top {
        layer_groups.push(NON_OVERLAY_LAYER_LEVELS);
    }
    layer_groups.push(OVERLAY_LAYER_LEVELS);
    for levels in layer_groups {
        for &layer in levels {
            for record in state
                .layer_shell
                .mapped_surfaces_for_output_and_layer(scene_output_id, layer)
            {
                if !record.wl_surface.alive() {
                    continue;
                }
                for (popup, _) in collect_layer_popups_back_to_front(record) {
                    let popup_wl = popup.wl_surface();
                    if !popup_wl.alive() {
                        continue;
                    }
                    for (surf, _) in collect_surface_tree_back_to_front(popup_wl, (0, 0)) {
                        if node_effective_opacity(1.0, &surf, true) <= 0.01 {
                            continue;
                        }
                        if let Some(resolved) = synced.get(&surf) {
                            insert_surface_keys(
                                active_keys,
                                output_id_raw,
                                &surf,
                                resolved.surface_size,
                            );
                        }
                    }
                }
            }
        }
    }
}

pub(super) struct ActiveClientBlurQuery<'a> {
    pub(super) state: &'a KylverState,
    pub(super) synced: &'a SyncedSurfaceBuffers,
    pub(super) ordered_windows: &'a [OrderedVisibleWindow],
    pub(super) output_id_raw: u32,
    pub(super) scene_output_id: kylver_core::OutputId,
    pub(super) has_fullscreen: bool,
    pub(super) overview_active: bool,
}

pub(super) fn fill_active_client_backdrop_keys(
    active_keys: &mut HashSet<BackdropCacheKey>,
    query: &ActiveClientBlurQuery<'_>,
) {
    if query.state.client_backdrop_blur_px() == 0 {
        return;
    }
    for item in query.ordered_windows {
        insert_window_client_keys(
            active_keys,
            query.output_id_raw,
            query.state,
            query.synced,
            item,
            query.overview_active,
        );
    }
    insert_layer_client_keys(
        active_keys,
        query.output_id_raw,
        query.state,
        query.synced,
        query.scene_output_id,
        (query.has_fullscreen, query.overview_active),
    );
}
