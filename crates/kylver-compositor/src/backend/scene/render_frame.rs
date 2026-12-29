// SPDX-License-Identifier: MIT

use kylver_gpu::wgpu;
use std::{collections::HashSet, time::Instant};

use kylver_core::{OVERVIEW_FILTER_HUD_INSET, Rect};
use kylver_gpu::{
    BlurPassStats, ClientBufferId, GpuError, ImportedClientTexture, MemfdPanelHost, PhysicalRect,
    SceneItem, VulkanHostContext,
};
use kylver_protocol::wayland::server::kylver_shell_manager_v1::PanelLayer;

use crate::state::KylverState;

use super::{
    FrameRenderRequest, StageBSceneHost,
    backdrop::{BackdropOutputGeometry, PlannedPanelBackdrop},
    damage_snapshot::{DamageSnapshotInput, build_output_damage_snapshot},
    output_viewport::{
        IntermediateResolveTarget, OutputSceneViewport, encode_intermediate_to_target_pass,
    },
    quads::{physical_pixels_per_logical, screen_pose},
    render_backdrop::{
        PanelLayerPlanCtx, Stage2EncodeState, Stage2PassConfig, emit_panel_layer_items,
    },
    render_frame_prep::PreparedFrameScene,
    render_overlays::{
        CursorAndDndEmitCtx, OverviewEmitCtx, emit_bell_and_overview_huds,
        emit_dnd_and_cursor_layers, emit_ime_popups_layer, emit_overview_backdrop_and_stage,
        emit_overview_card_labels, emit_wallpaper_layer,
    },
    render_windows::{
        WindowEmitCtx, emit_managed_windows_layer, emit_override_redirect_layer,
        emit_xdg_popups_layer,
    },
    targets::{
        encode_hdr_resolve_pass_inner, return_stage2_hdr_target, select_stage2_hdr_target,
        submit_stage_b_commands, take_or_create_intermediate_target_fields,
    },
    types::{
        BLUR_HDR_SCENE_SOURCE_ID, BLUR_INTERMEDIATE_SOURCE_ID, OutputRenderTargetSpec,
        StageBFrameReport, StageBRenderOptions, StageBSubmitHooks,
    },
};

fn compute_local_drop_preview(
    state: &KylverState,
    viewport: &OutputSceneViewport,
    isolating_or_overview: bool,
) -> Option<Rect> {
    if isolating_or_overview {
        return None;
    }
    let r = state.core.drop_preview()?;
    let local = Rect::new(
        r.x - viewport.src_origin.0,
        r.y - viewport.src_origin.1,
        r.width,
        r.height,
    );
    let [w, h] = viewport.src_logical_size;
    let intersects_x = local.x < w && local.x + local.width > 0.0;
    let intersects_y = local.y < h && local.y + local.height > 0.0;
    (intersects_x && intersects_y).then_some(local)
}

fn compute_viewport_clip(
    viewport: &OutputSceneViewport,
    flags: (bool, bool, bool, bool),
    insets: (i32, f32),
) -> Option<Rect> {
    let (overview_active, isolating_window, is_workspace_sliding, has_fullscreen) = flags;
    let (top_inset, overview_avail_top) = insets;
    if isolating_window {
        return None;
    }
    let [w, h] = viewport.src_logical_size;
    if overview_active {
        return Some(Rect::new(
            0.0,
            overview_avail_top,
            w,
            (h - overview_avail_top).max(1.0),
        ));
    }
    let slide_clip_bar = is_workspace_sliding && top_inset > 0;
    if slide_clip_bar && !has_fullscreen {
        return Some(Rect::new(
            0.0,
            top_inset as f32,
            w,
            (h - top_inset as f32).max(1.0),
        ));
    }
    None
}

fn has_transient_overlay_damage(
    state: &KylverState,
    now: Instant,
    overview_active: bool,
    isolating_window: bool,
) -> bool {
    if isolating_window {
        return false;
    }
    let bell = !state.core.is_locked()
        && state.last_visual_bell().is_some()
        && state.visual_bell_alpha(now) > 0.0;
    let drop_preview = !overview_active && state.core.drop_preview().is_some();
    bell || drop_preview
}

fn has_animated_damage(
    host: &StageBSceneHost,
    state: &KylverState,
    prepared: &PreparedFrameScene,
) -> bool {
    let motion = state.reconciler.is_workspace_sliding() || state.reconciler.is_animating();
    let fades = !prepared.active_fades.is_empty() || host.has_active_wallpaper_animation();
    motion || fades
}

fn should_force_full_frame_damage(
    host: &StageBSceneHost,
    state: &KylverState,
    prepared: &PreparedFrameScene,
    isolating_window: bool,
) -> bool {
    let structural = prepared.viewport.mirror_letterbox.is_some()
        || isolating_window
        || prepared.overview_active;
    structural
        || has_animated_damage(host, state, prepared)
        || has_transient_overlay_damage(
            state,
            prepared.now,
            prepared.overview_active,
            isolating_window,
        )
}

fn compute_partial_damage_plan(
    host: &StageBSceneHost,
    state_and_panels: (&KylverState, &MemfdPanelHost),
    prepared: &PreparedFrameScene,
    damage_args: (&mut StageBSubmitHooks<'_>, bool, bool, bool),
) -> Option<Vec<PhysicalRect>> {
    let (state, panel_host_ref) = state_and_panels;
    let (hooks, isolating_window, use_intermediate, any_dirty_backdrop) = damage_args;
    let StageBSubmitHooks::Scanout(scanout) = hooks else {
        return None;
    };
    let damage_hook = scanout.damage.as_mut()?;

    let vp = &prepared.viewport;
    let force_full_frame = should_force_full_frame_damage(host, state, prepared, isolating_window);
    let px_per_logical =
        physical_pixels_per_logical(vp.scene_phys_size, vp.src_logical_size, vp.scene_transform);
    let snapshot = build_output_damage_snapshot(&DamageSnapshotInput {
        tracker: damage_hook.tracker,
        state,
        panel_host: panel_host_ref,
        synced: &prepared.synced,
        ordered_windows: &prepared.ordered_windows,
        window_ssd_specs: &prepared.window_ssd_specs,
        window_decorations: &host.window_decorations,
        deco_view_ids: &host.deco_view_ids,
        deco_content_revs: &host.deco_content_revs,
        panel_specs: &prepared.panel_specs,
        ssd_metrics: &prepared.colors.ssd_metrics,
        spec: vp.spec,
        src_origin: vp.src_origin,
        src_logical_size: vp.src_logical_size,
        scene_phys_size: vp.scene_phys_size,
        scene_scale: vp.scene_scale,
        scene_transform: vp.scene_transform,
        px_per_logical,
        multi_output: vp.multi_output,
        scene_output_id: vp.scene_output_id,
        target_workspace: prepared.target_workspace,
        theme_revision: prepared.theme_revision
            ^ state.decoration_registry.revision().rotate_left(32)
            ^ prepared.hdr_ctx.hdr_global_hash,
        wallpaper_generations: host.wallpapers.generations(vp.scene_output_id),
        has_fullscreen: prepared.has_fullscreen,
        active_color_matrix: vp.active_color_matrix,
        force_full_frame,
        software_cursor_metrics: prepared.software_cursor_metrics,
        ssd_hover_cursor: host.ssd_hover.cursor_icon(),
        overview_active: prepared.overview_active,
        isolating_window,
        is_workspace_sliding: state.reconciler.is_workspace_sliding(),
        hdr_ctx: &prepared.hdr_ctx,
    });
    let plan = damage_hook
        .tracker
        .plan_frame(damage_hook.slot_key, snapshot);
    // Never run a partial LoadOp::Load pass after an UNDEFINED->COLOR_ATTACHMENT_OPTIMAL acquire.
    let slot_contents_defined = scanout
        .acquire_slot
        .is_none_or(kylver_gpu::ScanoutSlot::has_defined_contents);
    let render_rects = select_partial_render_rects(
        plan.render_damage_rects.as_deref(),
        use_intermediate,
        any_dirty_backdrop,
        slot_contents_defined,
    );
    *damage_hook.plan_out = Some(plan);
    render_rects
}

pub(super) fn select_partial_render_rects(
    render_damage_rects: Option<&[PhysicalRect]>,
    use_intermediate: bool,
    any_dirty_backdrop: bool,
    slot_contents_defined: bool,
) -> Option<Vec<PhysicalRect>> {
    (!use_intermediate && !any_dirty_backdrop && slot_contents_defined)
        .then(|| render_damage_rects.map(<[PhysicalRect]>::to_vec))
        .flatten()
}

pub(super) fn build_overview_emit_ctx<'a>(
    host: &'a StageBSceneHost,
    state: &'a KylverState,
    prepared: &'a PreparedFrameScene,
    isolating_window: bool,
) -> OverviewEmitCtx<'a> {
    let vp = &prepared.viewport;
    let top_inset = vp
        .core_output_snap
        .as_ref()
        .map_or_else(|| state.core.top_inset(), |o| o.insets.top)
        .max(0);
    let has_filter_bar = prepared.overview_active;
    let avail_top = top_inset as f32
        + if has_filter_bar {
            OVERVIEW_FILTER_HUD_INSET
        } else {
            0.0
        };
    let scroll = if prepared.overview_active {
        state.reconciler.overview_scroll_offset()
    } else {
        (0.0, 0.0)
    };
    let viewport_clip = compute_viewport_clip(
        vp,
        (
            prepared.overview_active,
            isolating_window,
            state.reconciler.is_workspace_sliding(),
            prepared.has_fullscreen,
        ),
        (top_inset, avail_top),
    );
    OverviewEmitCtx {
        state,
        viewport: vp,
        deco_view_ids: &host.deco_view_ids,
        section_plans: &host.overview_section_plans,
        card_plans: &host.overview_card_plans,
        filter_bar: host.overview_filter_bar,
        empty_state: host.overview_empty_state,
        target_strip: host.overview_target_strip,
        overview_active: prepared.overview_active,
        isolating_window,
        has_filter_bar,
        top_inset,
        avail_top,
        scroll,
        viewport_clip,
    }
}

pub(super) fn build_window_emit_ctx<'a, 's>(
    host: &'s StageBSceneHost,
    state_and_panels: (&'s KylverState, &'s MemfdPanelHost),
    prepared: &'a PreparedFrameScene,
    ov_ctx: &OverviewEmitCtx<'_>,
    wallpaper_blur_layers: &'s [super::wallpaper_blur::BlurredWallpaperLayer],
    wallpaper_light_env: Option<super::wallpaper_light::WallpaperLightEnv>,
) -> WindowEmitCtx<'a, 's>
where
    'a: 's,
{
    let (state, panel_host) = state_and_panels;
    let vp = &prepared.viewport;
    let is_workspace_sliding = state.reconciler.is_workspace_sliding();
    WindowEmitCtx {
        state,
        panel_host,
        synced: &prepared.synced,
        viewport: vp,
        hdr_ctx: &prepared.hdr_ctx,
        window_ssd_specs: &prepared.window_ssd_specs,
        ssd_instances: &prepared.ssd_instances,
        ssd_metrics: prepared.colors.ssd_metrics,
        ssd_bar_color: prepared.colors.ssd_bar_color,
        ssd_raised_color: prepared.colors.ssd_raised_color,
        window_decorations: &host.window_decorations,
        deco_view_ids: &host.deco_view_ids,
        active_fades: &prepared.active_fades,
        px_per_logical: physical_pixels_per_logical(
            vp.scene_phys_size,
            vp.src_logical_size,
            vp.scene_transform,
        ),
        viewport_clip: ov_ctx.viewport_clip,
        overview_active: prepared.overview_active,
        isolating_window: ov_ctx.isolating_window,
        sliding_this_output: is_workspace_sliding
            && (!vp.multi_output || state.core.focused_output() == vp.scene_output_id),
        cull_top: if prepared.overview_active && !ov_ctx.isolating_window {
            ov_ctx.avail_top
        } else {
            0.0
        },
        pad_color: prepared.colors.pad_color,
        drop_preview_rect: compute_local_drop_preview(
            state,
            vp,
            ov_ctx.isolating_window || prepared.overview_active,
        ),
        drop_preview_color: prepared.colors.drop_preview_color,
        grabbed_id: state.core.grabbed_window(),
        wallpaper_blur_layers,
        wallpaper_light_env,
        clear_color: prepared.colors.clear_color,
    }
}

impl StageBSceneHost {
    fn emit_upper_scene_layers<'a>(
        &self,
        ctxs: (&PanelLayerPlanCtx<'_>, &WindowEmitCtx<'a, '_>),
        prepared_and_state: (&'a PreparedFrameScene, &'a KylverState, bool),
        out: (&mut Vec<SceneItem<'a>>, &mut Vec<PlannedPanelBackdrop>),
    ) {
        let (panel_ctx, win_ctx) = ctxs;
        let (prepared, state, isolating_window) = prepared_and_state;
        let (pending_items, planned_backdrops) = out;
        emit_panel_layer_items(panel_ctx, PanelLayer::Bar, pending_items, planned_backdrops);
        emit_xdg_popups_layer(pending_items, win_ctx, &prepared.ordered_windows);
        emit_override_redirect_layer(pending_items, win_ctx);
        emit_panel_layer_items(panel_ctx, PanelLayer::Top, pending_items, planned_backdrops);
        emit_panel_layer_items(
            panel_ctx,
            PanelLayer::Overlay,
            pending_items,
            planned_backdrops,
        );
        emit_ime_popups_layer(
            pending_items,
            (state, &prepared.viewport),
            &prepared.hdr_ctx,
            (&prepared.synced, isolating_window),
        );
        emit_dnd_and_cursor_layers(
            pending_items,
            &CursorAndDndEmitCtx {
                state,
                synced: &prepared.synced,
                viewport: &prepared.viewport,
                hdr_ctx: &prepared.hdr_ctx,
                software_cursor_metrics: prepared.software_cursor_metrics,
                ssd_hover_cursor: self.ssd_hover.cursor_icon(),
                overview_active: prepared.overview_active,
                isolating_window,
            },
        );
    }

    pub(super) fn build_panel_layer_plan_ctx<'a>(
        &'a self,
        panel_host_ref: &'a MemfdPanelHost,
        prepared: &'a PreparedFrameScene,
        fmt_and_gens: (wgpu::TextureFormat, &'a [(u64, u64)]),
    ) -> PanelLayerPlanCtx<'a> {
        let (target_format, deco_external_gens) = fmt_and_gens;
        let vp = &prepared.viewport;
        PanelLayerPlanCtx {
            host: self,
            panel_host: panel_host_ref,
            panel_specs: &prepared.panel_specs,
            output_id_raw: vp.spec.output_id.0,
            geometry: BackdropOutputGeometry {
                scene_phys_size: vp.scene_phys_size,
                src_logical_size: vp.src_logical_size,
                scene_scale: vp.scene_scale,
                scene_transform: vp.scene_transform,
                target_format,
                color_target: prepared.hdr_ctx.blur_color_target(),
                clear_color: prepared.colors.clear_color,
            },
            deco_external_gens,
        }
    }

    fn emit_background_layers(
        panel_ctx: &PanelLayerPlanCtx<'_>,
        prepared: &PreparedFrameScene,
        pending_items: &mut Vec<SceneItem<'_>>,
        planned_backdrops: &mut Vec<PlannedPanelBackdrop>,
    ) {
        emit_wallpaper_layer(
            pending_items,
            &prepared.wallpaper_draws,
            prepared.viewport.src_logical_size,
            &prepared.hdr_ctx,
        );
        emit_panel_layer_items(
            panel_ctx,
            PanelLayer::Background,
            pending_items,
            planned_backdrops,
        );
        emit_panel_layer_items(
            panel_ctx,
            PanelLayer::Bottom,
            pending_items,
            planned_backdrops,
        );
    }

    fn collect_stage1_items<'a>(
        &self,
        mut contents: Option<&mut crate::presentation::FrameContents>,
        state: &'a KylverState,
        panel_host_ref: &'a MemfdPanelHost,
        prepared_and_fmt: (
            &'a PreparedFrameScene,
            wgpu::TextureFormat,
            StageBRenderOptions,
            &'a [super::wallpaper_blur::BlurredWallpaperLayer],
            Option<super::wallpaper_light::WallpaperLightEnv>,
        ),
    ) -> (Vec<SceneItem<'a>>, Vec<PlannedPanelBackdrop>) {
        let (prepared, target_format, options, wallpaper_blur_layers, wallpaper_light_env) =
            prepared_and_fmt;
        let isolating_window = options.only_window.is_some();
        let deco_external_gens: Vec<(u64, u64)> = self
            .deco_view_ids
            .values()
            .copied()
            .chain(self.ghost_icon_cache.external_view_generations())
            .chain(self.wallpaper_blurs.external_view_generations())
            .chain(self.wallpaper_lights.external_view_generations())
            .collect();
        let mut pending_items: Vec<SceneItem<'a>> =
            Vec::with_capacity(prepared.ordered_windows.len() * 8 + 24);
        let mut planned_backdrops: Vec<PlannedPanelBackdrop> =
            Vec::with_capacity(prepared.panel_specs.len());
        let panel_ctx = self.build_panel_layer_plan_ctx(
            panel_host_ref,
            prepared,
            (target_format, &deco_external_gens),
        );
        Self::emit_background_layers(
            &panel_ctx,
            prepared,
            &mut pending_items,
            &mut planned_backdrops,
        );

        let ov_ctx = build_overview_emit_ctx(self, state, prepared, isolating_window);
        emit_overview_backdrop_and_stage(&mut pending_items, &ov_ctx);
        let win_ctx = build_window_emit_ctx(
            self,
            (state, panel_host_ref),
            prepared,
            &ov_ctx,
            wallpaper_blur_layers,
            wallpaper_light_env,
        );
        let drop_emitted = emit_managed_windows_layer(
            contents.as_deref_mut(),
            &mut pending_items,
            &win_ctx,
            &prepared.ordered_windows,
            &panel_ctx,
            &mut planned_backdrops,
        );
        emit_overview_card_labels(&mut pending_items, &ov_ctx, &prepared.ordered_windows);
        if !drop_emitted && let Some(preview_rect) = win_ctx.drop_preview_rect {
            pending_items.push(SceneItem::SolidRect {
                pose: screen_pose(preview_rect, 1.0),
                corner_radius_px: 0.0,
                color: prepared.colors.drop_preview_color,
                clip_rect: None,
                color_uniforms: None,
            });
        }
        emit_bell_and_overview_huds(&mut pending_items, &ov_ctx);
        self.emit_upper_scene_layers(
            (&panel_ctx, &win_ctx),
            (prepared, state, isolating_window),
            (&mut pending_items, &mut planned_backdrops),
        );
        if let Some(contents) = contents {
            contents.record_draws(state, &pending_items);
        }
        (pending_items, planned_backdrops)
    }

    fn should_render_frozen_frame(
        &mut self,
        state: &KylverState,
        spec: OutputRenderTargetSpec,
        options: StageBRenderOptions,
    ) -> bool {
        if !state.capture.is_frozen() && self.has_frozen_frames() {
            self.clear_frozen_frames();
        }
        let scene_output_id = spec.mirror_source.unwrap_or(spec.output_id);
        let live_full_frame = !options.exclude_capture_ui && options.only_window.is_none();
        live_full_frame
            && state.capture.is_frozen()
            && (self.frozen_outputs.contains_key(&scene_output_id)
                || self.frozen_hdr_outputs.contains_key(&scene_output_id))
    }

    fn finish_stage2_and_submit(
        &mut self,
        ctx_and_enc: (&VulkanHostContext, wgpu::CommandEncoder),
        drawn_dmabuf_ids: &[ClientBufferId],
        meta: (StageBSubmitHooks<'_>, usize, usize, BlurPassStats, bool),
    ) -> Result<StageBFrameReport, GpuError> {
        let (ctx, encoder) = ctx_and_enc;
        let (hooks, dirty_panels_encoded, scene_passes_encoded, total_blur_stats, use_intermediate) =
            meta;
        let active_dmabuf_textures: Vec<&ImportedClientTexture> = drawn_dmabuf_ids
            .iter()
            .filter_map(|&id| self.dmabuf_cache.get(id))
            .collect();
        let active_dmabuf_count = active_dmabuf_textures.len();
        let submitted_command_buffers =
            submit_stage_b_commands(ctx, encoder, &active_dmabuf_textures, hooks)?;

        Ok(StageBFrameReport {
            dirty_panels_encoded,
            scene_passes_encoded,
            blur_stats: total_blur_stats,
            compositor_stats: self.compositor.stats(),
            active_dmabuf_count,
            used_intermediate_blur_target: use_intermediate,
            submitted_command_buffers,
        })
    }

    fn finalize_intermediate_resolve(
        &mut self,
        ctx_and_enc: (&VulkanHostContext, &mut wgpu::CommandEncoder),
        vp_and_target: (&OutputSceneViewport, &IntermediateResolveTarget<'_>),
        stage2_and_inter: (
            Result<(), GpuError>,
            Option<super::targets::PooledRenderTarget>,
        ),
    ) -> Result<usize, GpuError> {
        let (stage2_res, taken_intermediate) = stage2_and_inter;
        match (stage2_res, taken_intermediate) {
            (Err(err), Some(inter)) => {
                self.intermediate_target = Some(inter);
                Err(err)
            }
            (Err(err), None) => Err(err),
            (Ok(()), Some(inter)) => {
                let res = encode_intermediate_to_target_pass(
                    &mut self.compositor,
                    ctx_and_enc,
                    vp_and_target.0,
                    (&inter, vp_and_target.1),
                );
                self.intermediate_target = Some(inter);
                res.map(|()| 1)
            }
            (Ok(()), None) => Ok(0),
        }
    }

    fn resolve_stage2_intermediate_setup(
        &mut self,
        ctx: &VulkanHostContext,
        vp: &OutputSceneViewport,
        hdr_ctx: &super::hdr_resolve::OutputHdrFrameState,
        req_and_backdrops: (&mut FrameRenderRequest<'_>, &[PlannedPanelBackdrop]),
    ) -> (
        bool,
        bool,
        bool,
        Option<super::targets::PooledRenderTarget>,
        Option<(u64, u64)>,
    ) {
        let (req, planned_backdrops) = req_and_backdrops;
        let any_dirty_blur = planned_backdrops
            .iter()
            .any(|b| b.phys_region.blur_px > 0 && b.cached_hit.is_none());
        let target_supports_sampling = req
            .target
            .texture
            .is_some_and(|tex| tex.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING));
        if hdr_ctx.uses_hdr_scene {
            let allow_direct_linear = !(any_dirty_blur && !target_supports_sampling);
            let sel = select_stage2_hdr_target(
                &mut self.intermediate_target,
                req.hdr_scene_target.as_deref_mut(),
                &mut self.next_target_generation,
                ctx,
                vp,
                req.target.format,
                allow_direct_linear,
            );
            let blur_key = sel.taken.as_ref().map_or_else(
                || {
                    req.options.target_source_key.filter(|&(source_id, _)| {
                        source_id != BLUR_INTERMEDIATE_SOURCE_ID
                            && source_id != BLUR_HDR_SCENE_SOURCE_ID
                    })
                },
                |inter| Some((BLUR_HDR_SCENE_SOURCE_ID, inter.generation)),
            );
            return (
                sel.use_intermediate,
                sel.use_slot_hdr,
                sel.just_allocated,
                sel.taken,
                blur_key,
            );
        }

        let use_intermediate = vp.mirror_letterbox.is_some()
            || vp.active_color_matrix.is_some()
            || (any_dirty_blur && !target_supports_sampling);
        let taken_intermediate = use_intermediate.then(|| {
            take_or_create_intermediate_target_fields(
                &mut self.intermediate_target,
                &mut self.next_target_generation,
                ctx,
                (
                    vp.scene_phys_size.0,
                    vp.scene_phys_size.1,
                    req.target.format,
                ),
            )
        });
        let blur_source_key = taken_intermediate.as_ref().map_or_else(
            || {
                req.options.target_source_key.filter(|&(source_id, _)| {
                    source_id != BLUR_INTERMEDIATE_SOURCE_ID
                        && source_id != BLUR_HDR_SCENE_SOURCE_ID
                })
            },
            |inter| Some((BLUR_INTERMEDIATE_SOURCE_ID, inter.generation)),
        );
        (
            use_intermediate,
            false,
            false,
            taken_intermediate,
            blur_source_key,
        )
    }

    fn run_stage2_passes_and_resolve<'a>(
        &mut self,
        pass_cfg: Stage2PassConfig<'_>,
        encoder_and_resolve: (&mut wgpu::CommandEncoder, &IntermediateResolveTarget<'_>),
        pending_and_inter: (
            Vec<SceneItem<'a>>,
            Vec<PlannedPanelBackdrop>,
            Option<super::targets::PooledRenderTarget>,
        ),
    ) -> (
        HashSet<ClientBufferId>,
        Vec<ClientBufferId>,
        usize,
        BlurPassStats,
        Result<usize, GpuError>,
    ) {
        let (encoder, resolve_target) = encoder_and_resolve;
        let (pending_items, planned_backdrops, taken_intermediate) = pending_and_inter;
        let mut drawn_dmabuf_set = std::mem::take(&mut self.active_dmabuf_set_scratch);
        drawn_dmabuf_set.clear();
        let mut stage2 = new_stage2_encode_state(
            encoder,
            pending_items.len() + planned_backdrops.len(),
            drawn_dmabuf_set,
            pass_cfg.viewport.scene_phys_size,
        );
        let stage2_res = {
            let active_cfg = Stage2PassConfig {
                active_view: taken_intermediate
                    .as_ref()
                    .map_or(resolve_target.view, |t| &t.view),
                ..pass_cfg
            };
            self.encode_stage2_scene_and_backdrops(
                &active_cfg,
                &mut stage2,
                (pending_items, planned_backdrops),
            )
        };
        let extra = self.finalize_intermediate_resolve(
            (pass_cfg.ctx, stage2.encoder),
            (pass_cfg.viewport, resolve_target),
            (stage2_res, taken_intermediate),
        );
        (
            stage2.drawn_dmabuf_set,
            stage2.drawn_dmabuf_ids,
            stage2.scene_passes_encoded,
            stage2.total_blur_stats,
            extra,
        )
    }

    fn ensure_wallpaper_blurs_for_frame(
        &mut self,
        ctx_and_enc: (&VulkanHostContext, &mut wgpu::CommandEncoder),
        prepared: &PreparedFrameScene,
        (target_format, only_window): (wgpu::TextureFormat, bool),
    ) -> Result<super::wallpaper_blur::WallpaperBlurFrameResult, GpuError> {
        let (ctx, encoder) = ctx_and_enc;
        let res = if !only_window {
            let blur_req = super::wallpaper_blur::WallpaperBlurRequest {
                render_output_id: prepared.viewport.spec.output_id,
                ordered_windows: &prepared.ordered_windows,
                wallpaper_draws: &prepared.wallpaper_draws,
                wallpaper_slots: self.wallpapers.slots(prepared.viewport.scene_output_id),
                target_format,
                output_size: prepared.viewport.scene_phys_size,
                color_target: prepared.hdr_ctx.blur_color_target(),
                hdr_ctx: &prepared.hdr_ctx,
            };
            self.wallpaper_blurs.ensure_for_output(
                &blur_req,
                &mut super::wallpaper_blur::WallpaperBlurGpu {
                    shm_cache: &self.shm_cache,
                    backdrop_blur: &mut self.backdrop_blur,
                    compositor: &mut self.compositor,
                    ctx,
                    encoder,
                },
            )?
        } else {
            super::wallpaper_blur::WallpaperBlurFrameResult::default()
        };
        for view_id in &res.evicted_view_ids {
            let _ = self
                .compositor
                .evict_texture(kylver_gpu::SceneTextureKey::ExternalView(*view_id));
        }
        Ok(res)
    }

    fn ensure_wallpaper_lights_for_frame(
        &mut self,
        ctx_and_enc: (&VulkanHostContext, &mut wgpu::CommandEncoder),
        prepared: &PreparedFrameScene,
        (target_format, only_window): (wgpu::TextureFormat, bool),
    ) -> Result<super::wallpaper_light::WallpaperLightFrameResult, GpuError> {
        let (ctx, encoder) = ctx_and_enc;
        let needed = !only_window
            && prepared.ordered_windows.iter().any(|w| {
                self.window_decorations
                    .get(&w.id)
                    .is_some_and(|p| p.brushed_metal_border.is_some())
            });
        let light_req = super::wallpaper_light::WallpaperLightRequest {
            render_output_id: prepared.viewport.spec.output_id,
            needed,
            wallpaper_draws: &prepared.wallpaper_draws,
            wallpaper_slots: self.wallpapers.slots(prepared.viewport.scene_output_id),
            target_format,
            output_size: prepared.viewport.scene_phys_size,
            color_target: prepared.hdr_ctx.blur_color_target(),
            clear_color: prepared.colors.clear_color,
            hdr_ctx: &prepared.hdr_ctx,
        };
        let res = self.wallpaper_lights.ensure_for_output(
            &light_req,
            &mut super::wallpaper_light::WallpaperLightGpu {
                shm_cache: &self.shm_cache,
                backdrop_blur: &mut self.backdrop_blur,
                compositor: &mut self.compositor,
                ctx,
                encoder,
            },
        )?;
        for view_id in &res.evicted_view_ids {
            let _ = self
                .compositor
                .evict_texture(kylver_gpu::SceneTextureKey::ExternalView(*view_id));
        }
        Ok(res)
    }

    fn encode_stage2_and_resolve(
        &mut self,
        state_and_panels: (&KylverState, &MemfdPanelHost),
        encoder_and_req: (&mut wgpu::CommandEncoder, &mut FrameRenderRequest<'_>),
        prepared: PreparedFrameScene,
    ) -> Result<(Vec<ClientBufferId>, usize, BlurPassStats, bool, usize), GpuError> {
        let (state, panel_host_ref) = state_and_panels;
        let (encoder, req) = encoder_and_req;
        let ctx = panel_host_ref.context();
        let scene_target_format = if prepared.hdr_ctx.uses_hdr_scene {
            wgpu::TextureFormat::Rgba16Float
        } else {
            req.target.format
        };
        let wallpaper_blur_res = self.ensure_wallpaper_blurs_for_frame(
            (ctx, encoder),
            &prepared,
            (scene_target_format, req.options.only_window.is_some()),
        )?;
        let wallpaper_light_res = self.ensure_wallpaper_lights_for_frame(
            (ctx, encoder),
            &prepared,
            (scene_target_format, req.options.only_window.is_some()),
        )?;
        let mut wallpaper_blur_stats = wallpaper_blur_res.stats;
        wallpaper_blur_stats.accumulate(wallpaper_light_res.stats);
        let contents = match &mut req.hooks {
            StageBSubmitHooks::Scanout(scanout) => scanout.contents.as_deref_mut(),
            StageBSubmitHooks::CommandBuffers { .. } => None,
        };
        let (pending_items, planned_backdrops) = self.collect_stage1_items(
            contents,
            state,
            panel_host_ref,
            (
                &prepared,
                scene_target_format,
                req.options,
                wallpaper_blur_res.layers(),
                wallpaper_light_res.env,
            ),
        );

        let any_dirty_backdrop = planned_backdrops.iter().any(|b| b.cached_hit.is_none());
        let vp = &prepared.viewport;
        let (
            use_intermediate,
            use_slot_hdr_target,
            hdr_target_just_allocated,
            taken_intermediate,
            blur_source_key,
        ) = self.resolve_stage2_intermediate_setup(
            ctx,
            vp,
            &prepared.hdr_ctx,
            (req, &planned_backdrops),
        );
        let partial_damage_blocked = use_intermediate || hdr_target_just_allocated;
        let partial_render_damage = compute_partial_damage_plan(
            self,
            (state, panel_host_ref),
            &prepared,
            (
                &mut req.hooks,
                req.options.only_window.is_some(),
                partial_damage_blocked,
                any_dirty_backdrop,
            ),
        );
        let pass_cfg = Stage2PassConfig {
            ctx,
            panel_host: panel_host_ref,
            viewport: vp,
            active_view: req.target.view,
            target_format: scene_target_format,
            clear_color: prepared.colors.clear_color,
            hdr_chrome: prepared.hdr_ctx.frame_hdr_chrome(),
            blur_source_key,
            partial_render_damage: partial_render_damage.as_deref(),
        };
        let resolve_target = IntermediateResolveTarget {
            view: req.target.view,
            format: req.target.format,
            clear_color: prepared.colors.clear_color,
        };
        let (drawn_dmabuf_set, drawn_dmabuf_ids, base_passes, total_blur_stats, extra_passes) =
            if prepared.hdr_ctx.uses_hdr_scene {
                let mut drawn_dmabuf_set = std::mem::take(&mut self.active_dmabuf_set_scratch);
                drawn_dmabuf_set.clear();
                let mut stage2 = new_stage2_encode_state(
                    encoder,
                    pending_items.len() + planned_backdrops.len(),
                    drawn_dmabuf_set,
                    pass_cfg.viewport.scene_phys_size,
                );
                let stage2_res = {
                    let active_cfg = Stage2PassConfig {
                        active_view: taken_intermediate
                            .as_ref()
                            .map_or(resolve_target.view, |t| &t.view),
                        ..pass_cfg
                    };
                    self.encode_stage2_scene_and_backdrops(
                        &active_cfg,
                        &mut stage2,
                        (pending_items, planned_backdrops),
                    )
                };
                let extra = match taken_intermediate {
                    None => stage2_res.map(|()| 0),
                    Some(inter) => {
                        let enc_res = stage2_res.and_then(|()| {
                            encode_hdr_resolve_pass_inner(
                                &mut self.hdr_output_pass,
                                (ctx, stage2.encoder),
                                (&prepared.hdr_ctx, vp, prepared.scene_hdr_peak_nits),
                                (
                                    &inter.view,
                                    resolve_target.view,
                                    resolve_target.format,
                                    use_slot_hdr_target
                                        .then_some(partial_render_damage.as_deref())
                                        .flatten(),
                                ),
                            )
                        });
                        return_stage2_hdr_target(
                            &mut self.intermediate_target,
                            req.hdr_scene_target.as_deref_mut(),
                            use_slot_hdr_target,
                            inter,
                        );
                        enc_res
                    }
                };
                (
                    stage2.drawn_dmabuf_set,
                    stage2.drawn_dmabuf_ids,
                    stage2.scene_passes_encoded,
                    stage2.total_blur_stats,
                    extra,
                )
            } else {
                self.run_stage2_passes_and_resolve(
                    pass_cfg,
                    (encoder, &resolve_target),
                    (pending_items, planned_backdrops, taken_intermediate),
                )
            };
        let dirty_panels_encoded = prepared.dirty_panels_encoded;
        let mut combined_blur_stats = wallpaper_blur_stats;
        combined_blur_stats.accumulate(total_blur_stats);
        self.restore_prepared_scratch(prepared, drawn_dmabuf_set);
        let scene_passes_encoded = base_passes + extra_passes?;
        Ok((
            drawn_dmabuf_ids,
            scene_passes_encoded,
            combined_blur_stats,
            use_intermediate,
            dirty_panels_encoded,
        ))
    }

    pub fn render_frame(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        mut req: FrameRenderRequest<'_>,
    ) -> Result<StageBFrameReport, GpuError> {
        if panel_host.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        let (out_w, out_h) = req.spec.physical_size;
        if out_w == 0 || out_h == 0 {
            return Err(GpuError::InvalidDimensions {
                width: out_w,
                height: out_h,
            });
        }

        if let StageBSubmitHooks::Scanout(scanout) = &mut req.hooks
            && let Some(contents) = scanout.contents.as_deref_mut()
        {
            contents.clear();
        }
        let _ = state.poll_session_lock();
        if state.core.is_locked() {
            self.clear_frozen_frames();
            return self.render_locked_output_frame_into_view_inner(
                state,
                panel_host,
                req.into_special_target(),
            );
        }
        if self.should_render_frozen_frame(state, req.spec, req.options) {
            return self.render_frozen_output_frame_into_view_inner(
                state,
                panel_host,
                req.into_special_target(),
            );
        }

        let mut encoder =
            panel_host
                .context()
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kylver-stage-b-frame-encoder"),
                });
        if let StageBSubmitHooks::Scanout(ref scanout) = req.hooks
            && let Some(acquire_slot) = scanout.acquire_slot
        {
            let _ = kylver_gpu::record_scanout_acquire(
                panel_host.context(),
                &mut encoder,
                acquire_slot,
            );
        }
        let mut deco_updated = false;
        let result =
            self.prepare_and_submit_frame(state, panel_host, (encoder, req, &mut deco_updated));
        self.settle_frame_submit_guards(panel_host, result.is_ok(), deco_updated);
        result
    }

    fn prepare_and_submit_frame(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        frame: (wgpu::CommandEncoder, FrameRenderRequest<'_>, &mut bool),
    ) -> Result<StageBFrameReport, GpuError> {
        let (encoder, req, deco_updated) = frame;
        let (prepared, encoder) = self.prepare_frame_scene(
            state,
            panel_host,
            (encoder, req.spec, req.options, req.is_offscreen_capture),
        )?;
        *deco_updated = prepared.deco_updated;
        self.encode_and_submit_prepared_frame(state, panel_host, (prepared, encoder, req))
    }

    fn settle_frame_submit_guards(
        &mut self,
        panel_host: &mut MemfdPanelHost,
        submitted: bool,
        deco_updated: bool,
    ) {
        let panel_guards = panel_host.take_pending_submit_guards();
        let deco_guards = self.decoration_host.take_batch_submit_guards();
        let ssd_guards = self.compositor.take_pending_submit_guards();
        if submitted {
            for guard in panel_guards
                .into_iter()
                .chain(deco_guards)
                .chain(ssd_guards)
            {
                guard.settle_submitted();
            }
            return;
        }
        let had_deco_guards = !deco_guards.is_empty();
        drop(panel_guards);
        drop(deco_guards);
        drop(ssd_guards);
        if deco_updated || had_deco_guards {
            // Decoration passes recorded into the unsubmitted encoder never ran on the GPU;
            // drop cached decoration keys/targets and reset staged glyph/FX state so the next
            // frame re-uploads and re-rasterizes them cleanly.
            self.clear_decorations();
            self.decoration_host.discard_unsubmitted_batch();
        }
    }

    fn encode_and_submit_prepared_frame(
        &mut self,
        state: &mut KylverState,
        panel_host: &MemfdPanelHost,
        frame: (
            super::render_frame_prep::PreparedFrameScene,
            wgpu::CommandEncoder,
            FrameRenderRequest<'_>,
        ),
    ) -> Result<StageBFrameReport, GpuError> {
        let (prepared, mut encoder, mut req) = frame;
        let (drawn_dmabuf_ids, scene_passes, blur_stats, use_intermediate, dirty_panels) = self
            .encode_stage2_and_resolve((state, panel_host), (&mut encoder, &mut req), prepared)?;

        let report = self.finish_stage2_and_submit(
            (panel_host.context(), encoder),
            &drawn_dmabuf_ids,
            (
                req.hooks,
                dirty_panels,
                scene_passes,
                blur_stats,
                use_intermediate,
            ),
        )?;
        if dirty_panels > 0 {
            let blocked = state.shell.protected_visible();
            for panel in state.shell.panels_mut() {
                panel.protection.finish(true);
            }
            if blocked && !state.shell.protected_visible() {
                state.bump_structure();
            }
        }
        Ok(report)
    }
}

fn new_stage2_encode_state<'a>(
    encoder: &'a mut wgpu::CommandEncoder,
    capacity: usize,
    drawn_dmabuf_set: HashSet<ClientBufferId>,
    scene_phys_size: (u32, u32),
) -> Stage2EncodeState<'a> {
    Stage2EncodeState {
        encoder,
        pass_items: Vec::with_capacity(capacity),
        drawn_dmabuf_set,
        drawn_dmabuf_ids: Vec::new(),
        scene_passes_encoded: 0,
        total_blur_stats: BlurPassStats {
            output_pixels: u64::from(scene_phys_size.0) * u64::from(scene_phys_size.1),
            ..BlurPassStats::default()
        },
        has_cleared_target: false,
    }
}
