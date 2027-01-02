// SPDX-License-Identifier: MIT

use kylver_gpu::wgpu;
use std::collections::HashSet;

use kylver_gpu::{
    BackdropCacheKey, BlurPassStats, ClientBufferId, ExternalTextureRef, GpuError, MemfdPanelHost,
    PhysicalRect, QuadColorUniforms, SceneFrame, SceneItem, SceneLoadOp, SceneQuad, SceneResources,
    SceneTextureKey, VulkanHostContext,
};
use kylver_protocol::wayland::server::kylver_shell_manager_v1::PanelLayer;

use super::{
    StageBSceneHost,
    backdrop::{
        BackdropFingerprintCaches, BackdropFingerprintTarget, BackdropOutputGeometry,
        PlannedPanelBackdrop, compute_panel_backdrop_fingerprint, compute_panel_logical_halo_rect,
        panel_backdrop_logical_bounds, panel_needs_backdrop,
    },
    output_viewport::OutputSceneViewport,
    panels::PanelDrawSpec,
    quads::screen_pose,
};

pub(super) const OFFSCREEN_BACKDROP_OUTPUT_BIT: u32 = BackdropCacheKey::OFFSCREEN_OUTPUT_BIT;

pub(super) struct PanelLayerPlanCtx<'a> {
    pub(super) host: &'a StageBSceneHost,
    pub(super) panel_host: &'a MemfdPanelHost,
    pub(super) panel_specs: &'a [PanelDrawSpec],
    pub(super) output_id_raw: u32,
    pub(super) cache_output_id: u32,
    pub(super) geometry: BackdropOutputGeometry,
    pub(super) deco_external_gens: &'a [(u64, u64)],
    pub(super) dirty_backdrop_panels: Option<&'a HashSet<u64>>,
}

fn plan_panel_backdrop_region(
    ctx: &PanelLayerPlanCtx<'_>,
    caches: &BackdropFingerprintCaches<'_>,
    panel_and_region: (u64, usize, &kylver_gpu::BackdropBlurRegion),
    prior: (usize, &[SceneItem<'_>], &[PlannedPanelBackdrop]),
) -> PlannedPanelBackdrop {
    let (panel_id, region_idx, blur_region) = panel_and_region;
    let (insert_before_item, prior_items, prior_backdrops) = prior;
    let geom = &ctx.geometry;
    let cache_key = BackdropCacheKey::with_region(ctx.cache_output_id, panel_id, region_idx as u32);
    let phys_region = blur_region.to_physical_transformed(
        geom.src_logical_size,
        geom.scene_phys_size,
        geom.scene_scale,
        geom.scene_transform,
    );
    let logical_halo_rect = compute_panel_logical_halo_rect(blur_region, phys_region.blur_px, geom);
    let target = BackdropFingerprintTarget {
        phys_region: &phys_region,
        logical_halo_rect,
        prior_items,
        prior_backdrops,
    };
    let fingerprint = compute_panel_backdrop_fingerprint(geom, &target, caches);
    let lookup = |fp: Option<_>| {
        ctx.host.backdrop_blur.lookup_cached_backdrop(
            cache_key,
            geom.target_format,
            geom.scene_phys_size,
            &phys_region,
            fp,
        )
    };
    let panel_unchanged = ctx
        .dirty_backdrop_panels
        .is_some_and(|dirty| !dirty.contains(&panel_id));
    let cached_hit = lookup(Some(fingerprint)).or_else(|| panel_unchanged.then(|| lookup(None))?);
    PlannedPanelBackdrop {
        insert_before_item,
        cache_key,
        phys_region,
        logical_output_bounds: panel_backdrop_logical_bounds(blur_region),
        fingerprint,
        cached_hit,
    }
}

pub(super) fn emit_panel_layer_items(
    ctx: &PanelLayerPlanCtx<'_>,
    layer: PanelLayer,
    pending_items: &mut Vec<SceneItem<'_>>,
    planned_backdrops: &mut Vec<PlannedPanelBackdrop>,
) {
    let caches = BackdropFingerprintCaches {
        dmabuf_cache: &ctx.host.dmabuf_cache,
        shm_cache: &ctx.host.shm_cache,
        buffer_commit_revs: &ctx.host.buffer_commit_revs,
        wallpaper_slots: ctx
            .host
            .wallpapers
            .slots(kylver_core::OutputId(ctx.output_id_raw)),
        cursor_generation: ctx.host.cursor_generation,
        panel_host: ctx.panel_host,
        deco_external_gens: ctx.deco_external_gens,
        deco_content_revs: &ctx.host.deco_content_revs,
        panel_specs: ctx.panel_specs,
    };
    for panel in ctx.panel_specs.iter().filter(|p| p.layer == layer) {
        let insert_before_item = pending_items.len();
        let panel_backdrop_start = planned_backdrops.len();
        for (region_idx, blur_region) in panel.blur_regions.iter().enumerate() {
            if !panel_needs_backdrop(blur_region) {
                continue;
            }
            let planned = plan_panel_backdrop_region(
                ctx,
                &caches,
                (panel.panel_id.0, region_idx, blur_region),
                (
                    insert_before_item,
                    pending_items,
                    &planned_backdrops[..panel_backdrop_start],
                ),
            );
            planned_backdrops.push(planned);
        }
        let mut quad = SceneQuad::new(screen_pose(panel.rect, 1.0));
        quad.corner_radii_px = match panel.blur_regions.as_slice() {
            [only] if only.rect == panel.rect => only.corner_radii_px,
            _ => [0.0; 4],
        };
        pending_items.push(SceneItem::TexturedQuad {
            texture: SceneTextureKey::ShellPanel(panel.panel_id),
            quad,
        });
    }
}

pub(super) struct Stage2PassConfig<'a> {
    pub(super) ctx: &'a VulkanHostContext,
    pub(super) panel_host: &'a MemfdPanelHost,
    pub(super) viewport: &'a OutputSceneViewport,
    pub(super) active_view: &'a wgpu::TextureView,
    pub(super) target_format: wgpu::TextureFormat,
    pub(super) clear_color: [f32; 4],
    pub(super) hdr_chrome: Option<QuadColorUniforms>,
    pub(super) blur_source_key: Option<(u64, u64)>,
    pub(super) partial_render_damage: Option<&'a [PhysicalRect]>,
}

pub(super) struct Stage2EncodeState<'a> {
    pub(super) encoder: &'a mut wgpu::CommandEncoder,
    pub(super) pass_items: Vec<SceneItem<'a>>,
    pub(super) drawn_dmabuf_set: HashSet<ClientBufferId>,
    pub(super) drawn_dmabuf_ids: Vec<ClientBufferId>,
    pub(super) scene_passes_encoded: usize,
    pub(super) total_blur_stats: BlurPassStats,
    pub(super) has_cleared_target: bool,
}

fn record_drawn_dmabufs(
    pass_items: &[SceneItem<'_>],
    skip_barriers: bool,
    set: &mut HashSet<ClientBufferId>,
    ids: &mut Vec<ClientBufferId>,
) {
    if skip_barriers {
        return;
    }
    for item in pass_items {
        if let SceneItem::TexturedQuad {
            texture: SceneTextureKey::ClientBuffer(buf_id),
            ..
        } = item
            && set.insert(*buf_id)
        {
            ids.push(*buf_id);
        }
    }
}

impl StageBSceneHost {
    fn flush_stage2_pass_items<'a>(
        &mut self,
        cfg: &Stage2PassConfig<'_>,
        state: &mut Stage2EncodeState<'a>,
        force_clear_if_uninitialized: bool,
    ) -> Result<(), GpuError> {
        let must_run = !state.pass_items.is_empty()
            || (force_clear_if_uninitialized && !state.has_cleared_target);
        if !must_run {
            return Ok(());
        }
        let skip_dmabuf_barriers = cfg
            .partial_render_damage
            .is_some_and(<[PhysicalRect]>::is_empty);
        record_drawn_dmabufs(
            &state.pass_items,
            skip_dmabuf_barriers,
            &mut state.drawn_dmabuf_set,
            &mut state.drawn_dmabuf_ids,
        );

        let load_op = if state.has_cleared_target {
            SceneLoadOp::Load
        } else {
            state.has_cleared_target = true;
            SceneLoadOp::Clear
        };
        let frame = SceneFrame {
            output_width: cfg.viewport.scene_phys_size.0,
            output_height: cfg.viewport.scene_phys_size.1,
            logical_size: cfg.viewport.src_logical_size,
            output_scale: cfg.viewport.scene_scale,
            output_transform: cfg.viewport.scene_transform,
            color_matrix: None,
            clear_color: cfg.clear_color,
            hdr_chrome: cfg.hdr_chrome,
            items: &state.pass_items,
        };
        let deco_external_views: Vec<(u64, ExternalTextureRef<'_>)> = self
            .deco_view_ids
            .iter()
            .filter_map(|(&surf_id, &(view_id, generation))| {
                let view = self.decoration_host.sampleable_view(surf_id)?;
                Some((view_id, ExternalTextureRef { view, generation }))
            })
            .chain(self.ghost_icon_cache.external_views())
            .chain(self.window_icon_cache.external_views())
            .chain(self.wallpaper_blurs.external_views())
            .collect();
        let mut resources = SceneResources {
            dmabufs: Some(&self.dmabuf_cache),
            shm: Some(&self.shm_cache),
            single_pixel: Some(&self.single_pixel_cache),
            panels: Some(cfg.panel_host),
            external_views: &deco_external_views,
            backdrop_blur: Some(&self.backdrop_blur),
            ssd_atlas: Some(self.ssd_builder.atlas_mut()),
        };
        self.compositor.encode_pass_with_damage(
            cfg.ctx,
            state.encoder,
            cfg.active_view,
            cfg.target_format,
            &frame,
            &mut resources,
            load_op,
            cfg.partial_render_damage,
        )?;
        state.scene_passes_encoded += 1;
        state.pass_items.clear();
        Ok(())
    }

    fn process_panel_backdrop_batch<'a>(
        &mut self,
        cfg: &Stage2PassConfig<'_>,
        state: &mut Stage2EncodeState<'a>,
        batch: Vec<PlannedPanelBackdrop>,
    ) -> Result<(), GpuError> {
        let needs_flush = batch
            .iter()
            .any(|b| b.cached_hit.is_none() && b.phys_region.blur_px > 0);
        if needs_flush {
            self.flush_stage2_pass_items(cfg, state, true)?;
        }

        let mut batch_items = Vec::with_capacity(batch.len());
        for backdrop in batch {
            if let Some(hit_quad) = backdrop.cached_hit {
                state.total_blur_stats.backdrop_cache_hits =
                    state.total_blur_stats.backdrop_cache_hits.saturating_add(1);
                batch_items.push(SceneItem::PhysicalTexturedQuad {
                    texture: SceneTextureKey::CachedBackdrop(hit_quad.key),
                    phys_rect: hit_quad.phys_rect,
                    color_uniforms: None,
                });
                continue;
            }

            let (maybe_quad, stats) = self.backdrop_blur.update_cached_backdrop(
                cfg.ctx,
                state.encoder,
                backdrop.cache_key,
                cfg.active_view,
                cfg.blur_source_key,
                cfg.target_format,
                cfg.viewport.scene_phys_size,
                &backdrop.phys_region,
                backdrop.fingerprint,
            )?;
            state.total_blur_stats.accumulate(stats);
            if let Some(quad) = maybe_quad {
                batch_items.push(SceneItem::PhysicalTexturedQuad {
                    texture: SceneTextureKey::CachedBackdrop(quad.key),
                    phys_rect: quad.phys_rect,
                    color_uniforms: None,
                });
            } else {
                let _ = self
                    .compositor
                    .evict_texture(SceneTextureKey::CachedBackdrop(backdrop.cache_key));
            }
        }
        state.pass_items.extend(batch_items);
        Ok(())
    }

    pub(super) fn encode_stage2_scene_and_backdrops<'a>(
        &mut self,
        cfg: &Stage2PassConfig<'_>,
        state: &mut Stage2EncodeState<'a>,
        pending_and_backdrops: (Vec<SceneItem<'a>>, Vec<PlannedPanelBackdrop>),
    ) -> Result<(), GpuError> {
        let (pending_items, planned_backdrops) = pending_and_backdrops;
        let mut planned_iter = pending_items.into_iter();
        let mut cursor = 0_usize;
        let mut backdrops_iter = planned_backdrops.into_iter().peekable();
        while let Some(first) = backdrops_iter.next() {
            let batch_insert = first.insert_before_item;
            while cursor < batch_insert {
                if let Some(item) = planned_iter.next() {
                    state.pass_items.push(item);
                }
                cursor += 1;
            }
            let mut batch = vec![first];
            while let Some(next) = backdrops_iter.peek() {
                if next.insert_before_item != batch_insert {
                    break;
                }
                if let Some(item) = backdrops_iter.next() {
                    batch.push(item);
                }
            }
            self.process_panel_backdrop_batch(cfg, state, batch)?;
        }
        state.pass_items.extend(planned_iter);
        self.flush_stage2_pass_items(cfg, state, true)
    }
}
