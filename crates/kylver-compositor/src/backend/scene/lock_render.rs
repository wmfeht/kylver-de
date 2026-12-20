//! Session-locked Stage B frame rendering (zero desktop leakage: only lock surface and lock cursor).

use kylver_core::{Rect, SessionLockPhase};
use kylver_gpu::{
    BlurPassStats, GpuError, HdrOutputEncodePass, ImportedClientTexture, MemfdPanelHost,
    OutputTargetEncoding, PanelId, SceneFrame, SceneItem, SceneLoadOp, SceneQuad, SceneResources,
    SceneTextureKey, VulkanHostContext, logical_rect_to_physical_transformed,
};
use smithay::{
    input::pointer::{CursorIcon, CursorImageStatus, CursorImageSurfaceData},
    reexports::wayland_server::{
        Resource,
        backend::{ClientId, ObjectId},
        protocol::wl_surface::WlSurface,
    },
    utils::{IsAlive, Logical, Point},
    wayland::compositor::with_states,
};

use crate::state::KylverState;

use super::{
    StageBSceneHost,
    cursor::{push_software_cursor_item, scale_to_scale_120},
    hdr_resolve::OutputHdrFrameState,
    output_viewport::{
        IntermediateResolveTarget, OutputSceneViewport, encode_intermediate_to_target_pass,
    },
    panels::{should_skip_rune_surface, sync_single_memfd_target},
    quads::{push_surface_tree_items_with_hdr, screen_pose},
    targets::{
        PooledRenderTarget, submit_stage_b_commands, take_or_create_intermediate_target_fields,
    },
    types::{
        OutputRenderTargetSpec, StageBFrameReport, StageBRenderOptions, StageBSubmitHooks,
        SyncedSurfaceBuffers,
    },
};

const LOCK_CLEAR_COLOR: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// Target view, format, render options, and submission hooks for a locked or frozen output frame.
pub(super) struct SpecialFrameTarget<'a> {
    pub(super) view: &'a wgpu::TextureView,
    pub(super) format: wgpu::TextureFormat,
    pub(super) spec: OutputRenderTargetSpec,
    pub(super) options: StageBRenderOptions,
    pub(super) hooks: StageBSubmitHooks<'a>,
    pub(super) hdr_scene_target: Option<&'a mut Option<PooledRenderTarget>>,
    pub(super) is_offscreen_capture: bool,
}

fn active_lock_cursor_surface(
    state: &KylverState,
    active_lock_client: Option<&ClientId>,
    include_cursor: bool,
) -> Option<WlSurface> {
    if !include_cursor {
        return None;
    }
    let lock_client = active_lock_client?;
    let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status else {
        return None;
    };
    let belongs_to_lock = cursor_surface.alive()
        && cursor_surface
            .client()
            .is_some_and(|client| client.id() == *lock_client);
    belongs_to_lock.then(|| cursor_surface.clone())
}

struct LockCursorEmitCtx<'a> {
    active_lock_client: Option<&'a ClientId>,
    lock_cursor_surface: Option<&'a WlSurface>,
    local_pointer: Point<f64, Logical>,
    metrics: (u32, u32, i32, i32),
}

struct LockFrameItemsCtx<'a> {
    lock_rune_panel_id: Option<PanelId>,
    committed_lock_surface: Option<&'a WlSurface>,
    active_lock_client: Option<&'a ClientId>,
    lock_cursor_surface: Option<&'a WlSurface>,
    software_cursor_metrics: Option<(u32, u32, i32, i32)>,
    synced: &'a SyncedSurfaceBuffers,
}

fn push_lock_cursor_items(
    items: &mut Vec<SceneItem<'_>>,
    state: &KylverState,
    hdr_ctx: &OutputHdrFrameState,
    cursor_ctx: LockCursorEmitCtx<'_>,
    synced: &SyncedSurfaceBuffers,
) {
    let LockCursorEmitCtx {
        active_lock_client,
        lock_cursor_surface,
        local_pointer,
        metrics: (w, h, hx, hy),
    } = cursor_ctx;
    let hidden =
        active_lock_client.is_some() && matches!(state.cursor_status, CursorImageStatus::Hidden);
    if hidden {
        return;
    }
    if let Some(cursor_surface) = lock_cursor_surface {
        let hotspot = with_states(cursor_surface, |states| {
            states
                .data_map
                .get::<CursorImageSurfaceData>()
                .map(|data| data.lock().map(|g| g.hotspot).unwrap_or_default())
                .unwrap_or_default()
        });
        let origin = (
            local_pointer.x.round() as i32 - hotspot.x,
            local_pointer.y.round() as i32 - hotspot.y,
        );
        let before = items.len();
        push_surface_tree_items_with_hdr(
            items,
            cursor_surface,
            (origin, 1.0),
            synced,
            (hdr_ctx, state, None),
        );
        if items.len() > before {
            return;
        }
    }
    push_software_cursor_item(items, local_pointer, (w, h), (hx, hy));
}

fn lock_software_cursor_icon(
    state: &KylverState,
    active_lock_client: Option<&ClientId>,
) -> CursorIcon {
    if active_lock_client.is_some()
        && let CursorImageStatus::Named(named) = state.cursor_status
    {
        named
    } else {
        CursorIcon::Default
    }
}

impl StageBSceneHost {
    fn reclaim_dead_lock_rune_surfaces(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
    ) {
        let _ = state.rune_surfaces.prune_dead_surfaces();
        for removed_id in state.rune_surfaces.take_removed_panel_ids() {
            let _ = panel_host.unregister_panel(removed_id);
            let _ = self
                .compositor
                .evict_texture(SceneTextureKey::ShellPanel(removed_id));
        }
    }

    /// Synchronizes and encodes **only** the `kylver_rune_surface_v1` backing `lock_surface_id`
    /// while locked, without touching any desktop `kylver-shell` panels or client Rune windows.
    fn sync_and_encode_lock_rune_surface(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        encoder_and_id: (&mut wgpu::CommandEncoder, &ObjectId),
    ) -> Result<(usize, Option<PanelId>), GpuError> {
        let (encoder, lock_surface_id) = encoder_and_id;
        self.reclaim_dead_lock_rune_surfaces(state, panel_host);

        let mut deferred_dones: Vec<(PanelId, u32, u32)> = Vec::new();
        let mut dirty_encoded = 0_usize;
        let mut resolved_panel_id = None;
        let mut device_lost = false;

        if let Some(record) = state.rune_surfaces.surface_mut(lock_surface_id)
            && !should_skip_rune_surface(record, panel_host)
        {
            match sync_single_memfd_target(record, panel_host, encoder, &mut deferred_dones) {
                Ok(n) => {
                    dirty_encoded = n;
                    if panel_host.panel(record.id).is_some() {
                        resolved_panel_id = Some(record.id);
                    }
                }
                Err(GpuError::DeviceLost) => device_lost = true,
                Err(_) => {}
            }
        }

        for (panel_id, slot_idx, frame_seq) in deferred_dones {
            state
                .rune_surfaces
                .queue_frame_done(panel_id, slot_idx, frame_seq);
        }
        if device_lost {
            state.rune_surfaces.flush_frame_dones();
            return Err(GpuError::DeviceLost);
        }
        Ok((dirty_encoded, resolved_panel_id))
    }

    fn resolve_locked_intermediate(
        &mut self,
        ctx_and_enc: (&VulkanHostContext, &mut wgpu::CommandEncoder),
        vp_and_target: (&OutputSceneViewport, &SpecialFrameTarget<'_>),
        inter: super::targets::PooledRenderTarget,
    ) -> Result<(), GpuError> {
        let (viewport, target) = vp_and_target;
        let resolve_target = IntermediateResolveTarget {
            view: target.view,
            format: target.format,
            clear_color: LOCK_CLEAR_COLOR,
        };
        let final_res = encode_intermediate_to_target_pass(
            &mut self.compositor,
            ctx_and_enc,
            viewport,
            (&inter, &resolve_target),
        );
        self.intermediate_target = Some(inter);
        final_res
    }

    pub(super) fn encode_special_hdr_resolve(
        &mut self,
        ctx_and_enc: (&VulkanHostContext, &mut wgpu::CommandEncoder),
        hdr_and_vp: (&OutputHdrFrameState, &OutputSceneViewport, f32),
        inter: &PooledRenderTarget,
        target: &SpecialFrameTarget<'_>,
    ) -> Result<usize, GpuError> {
        let (ctx, encoder) = ctx_and_enc;
        let (hdr_ctx, viewport, source_max_nits) = hdr_and_vp;
        let mirror_lb_phys = viewport.mirror_letterbox.map(|lb| {
            let phys = logical_rect_to_physical_transformed(
                lb.dst_rect,
                viewport.target_logical,
                viewport.spec.physical_size,
                viewport.effective_scale,
                viewport.spec.transform,
            );
            [phys.x, phys.y, phys.width, phys.height]
        });
        let params = hdr_ctx.encode_params(
            viewport.spec,
            mirror_lb_phys,
            viewport.spec.transform,
            source_max_nits,
        );
        if self.hdr_output_pass.is_none() {
            self.hdr_output_pass = Some(HdrOutputEncodePass::new(ctx)?);
        }
        let Some(pass) = self.hdr_output_pass.as_mut() else {
            return Ok(0);
        };
        pass.begin_frame();
        let encoded = pass.encode(
            ctx,
            encoder,
            &inter.view,
            target.view,
            target.format,
            &params,
            None,
        )?;
        Ok(usize::from(encoded))
    }

    fn encode_locked_passes(
        &mut self,
        panel_host_ref: &MemfdPanelHost,
        encoder: &mut wgpu::CommandEncoder,
        pass_ctx: (
            &OutputSceneViewport,
            &OutputHdrFrameState,
            &mut SpecialFrameTarget<'_>,
            &[SceneItem<'_>],
        ),
    ) -> Result<(usize, bool), GpuError> {
        let (viewport, hdr_ctx, target, pending_items) = pass_ctx;
        let ctx = panel_host_ref.context();
        let (scene_format, use_intermediate, use_slot_hdr, taken_intermediate) =
            if hdr_ctx.uses_hdr_scene {
                let direct_linear = viewport.spec.target_encoding
                    == OutputTargetEncoding::HdrLinearBt2020
                    && viewport.mirror_letterbox.is_none()
                    && target.format == wgpu::TextureFormat::Rgba16Float;
                if direct_linear {
                    (wgpu::TextureFormat::Rgba16Float, false, false, None)
                } else if viewport.mirror_letterbox.is_none()
                    && let Some(slot_opt) = target.hdr_scene_target.as_deref_mut()
                {
                    let taken = take_or_create_intermediate_target_fields(
                        slot_opt,
                        &mut self.next_target_generation,
                        ctx,
                        (
                            viewport.scene_phys_size.0,
                            viewport.scene_phys_size.1,
                            wgpu::TextureFormat::Rgba16Float,
                        ),
                    );
                    (wgpu::TextureFormat::Rgba16Float, false, true, Some(taken))
                } else {
                    let taken = take_or_create_intermediate_target_fields(
                        &mut self.intermediate_target,
                        &mut self.next_target_generation,
                        ctx,
                        (
                            viewport.scene_phys_size.0,
                            viewport.scene_phys_size.1,
                            wgpu::TextureFormat::Rgba16Float,
                        ),
                    );
                    (wgpu::TextureFormat::Rgba16Float, true, false, Some(taken))
                }
            } else {
                let use_inter =
                    viewport.mirror_letterbox.is_some() || viewport.active_color_matrix.is_some();
                let taken = use_inter.then(|| {
                    self.take_or_create_intermediate_target(
                        ctx,
                        viewport.scene_phys_size,
                        target.format,
                    )
                });
                (target.format, use_inter, false, taken)
            };
        let active_view = taken_intermediate.as_ref().map_or(target.view, |t| &t.view);

        let frame = SceneFrame {
            output_width: viewport.scene_phys_size.0,
            output_height: viewport.scene_phys_size.1,
            logical_size: viewport.src_logical_size,
            output_scale: viewport.scene_scale,
            output_transform: viewport.scene_transform,
            color_matrix: None,
            clear_color: LOCK_CLEAR_COLOR,
            hdr_chrome: hdr_ctx.frame_hdr_chrome(),
            items: pending_items,
        };
        let mut resources = SceneResources {
            dmabufs: Some(&self.dmabuf_cache),
            shm: Some(&self.shm_cache),
            single_pixel: Some(&self.single_pixel_cache),
            panels: Some(panel_host_ref),
            external_views: &[],
            backdrop_blur: None,
            ssd_atlas: None,
        };
        let pass_res = self.compositor.encode_pass(
            ctx,
            encoder,
            active_view,
            scene_format,
            &frame,
            &mut resources,
            SceneLoadOp::Clear,
        );
        if let Err(err) = pass_res {
            if let Some(inter) = taken_intermediate {
                if use_slot_hdr && let Some(slot_opt) = target.hdr_scene_target.as_deref_mut() {
                    *slot_opt = Some(inter);
                } else {
                    self.intermediate_target = Some(inter);
                }
            }
            return Err(err);
        }

        let mut scene_passes_encoded = 1_usize;
        if let Some(inter) = taken_intermediate {
            let resolve_res = if hdr_ctx.uses_hdr_scene {
                let res = self.encode_special_hdr_resolve(
                    (ctx, encoder),
                    (hdr_ctx, viewport, hdr_ctx.capture_sdr_white_nits),
                    &inter,
                    target,
                );
                if use_slot_hdr && let Some(slot_opt) = target.hdr_scene_target.as_deref_mut() {
                    *slot_opt = Some(inter);
                } else {
                    self.intermediate_target = Some(inter);
                }
                res
            } else {
                self.resolve_locked_intermediate((ctx, encoder), (viewport, target), inter)
                    .map(|()| 1)
            };
            scene_passes_encoded += resolve_res?;
        }
        Ok((scene_passes_encoded, use_intermediate))
    }

    fn build_locked_scene_items<'a>(
        state: &'a KylverState,
        panel_host_ref: &MemfdPanelHost,
        viewport: &OutputSceneViewport,
        hdr_ctx: &OutputHdrFrameState,
        lock_ctx: LockFrameItemsCtx<'_>,
    ) -> Vec<SceneItem<'a>> {
        let LockFrameItemsCtx {
            lock_rune_panel_id,
            committed_lock_surface,
            active_lock_client,
            lock_cursor_surface,
            software_cursor_metrics,
            synced,
        } = lock_ctx;
        let mut pending_items: Vec<SceneItem<'a>> = Vec::with_capacity(8);
        if let Some(panel_id) = lock_rune_panel_id {
            if panel_host_ref.panel(panel_id).is_some() {
                let rect = Rect::new(
                    0.0,
                    0.0,
                    viewport.src_logical_size[0],
                    viewport.src_logical_size[1],
                );
                pending_items.push(SceneItem::TexturedQuad {
                    texture: SceneTextureKey::ShellPanel(panel_id),
                    quad: SceneQuad::new(screen_pose(rect, 1.0)),
                });
            }
        } else if let Some(lock_wl) = committed_lock_surface {
            push_surface_tree_items_with_hdr(
                &mut pending_items,
                lock_wl,
                ((0, 0), 1.0),
                synced,
                (hdr_ctx, state, None),
            );
        }

        let local_pointer = viewport.local_pointer(state.pointer_location);
        if viewport.pointer_on_output(local_pointer)
            && let Some(metrics) = software_cursor_metrics
        {
            push_lock_cursor_items(
                &mut pending_items,
                state,
                hdr_ctx,
                LockCursorEmitCtx {
                    active_lock_client,
                    lock_cursor_surface,
                    local_pointer,
                    metrics,
                },
                synced,
            );
        }
        pending_items
    }

    fn sync_lock_frame_surfaces(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        encoder_and_output: (&mut wgpu::CommandEncoder, kylver_core::OutputId),
    ) -> Result<(Option<WlSurface>, usize, Option<PanelId>), GpuError> {
        let (encoder, scene_output_id) = encoder_and_output;
        let committed_lock_surface = (state.core.session_lock_phase() == SessionLockPhase::Locked)
            .then(|| {
                state
                    .session_lock
                    .committed_surface_for_output(scene_output_id)
                    .map(|entry| entry.lock_surface.wl_surface().clone())
            })
            .flatten();
        let (dirty_panels_encoded, lock_rune_panel_id) =
            if let Some(ref lock_wl) = committed_lock_surface {
                self.sync_and_encode_lock_rune_surface(state, panel_host, (encoder, &lock_wl.id()))?
            } else {
                self.reclaim_dead_lock_rune_surfaces(state, panel_host);
                (0, None)
            };
        Ok((
            committed_lock_surface,
            dirty_panels_encoded,
            lock_rune_panel_id,
        ))
    }

    fn resolve_lock_software_cursor(
        &mut self,
        ctx: &kylver_gpu::VulkanHostContext,
        state: &KylverState,
        cursor_req: (bool, Option<&ClientId>, f32),
    ) -> Result<Option<(u32, u32, i32, i32)>, GpuError> {
        let (include_cursor, active_lock_client, scene_scale) = cursor_req;
        if !include_cursor {
            return Ok(None);
        }
        let icon = lock_software_cursor_icon(state, active_lock_client);
        let scale_120 = scale_to_scale_120(scene_scale);
        self.ensure_software_cursor_uploaded(ctx, state, (icon, scale_120))
            .map(Some)
    }

    fn finish_and_submit_locked_frame(
        &self,
        ctx_and_enc: (&kylver_gpu::VulkanHostContext, wgpu::CommandEncoder),
        synced: &SyncedSurfaceBuffers,
        meta: (StageBSubmitHooks<'_>, usize, usize, bool, (u32, u32)),
    ) -> Result<StageBFrameReport, GpuError> {
        let (ctx, encoder) = ctx_and_enc;
        let (hooks, dirty_panels_encoded, scene_passes_encoded, used_intermediate, phys_size) =
            meta;
        let active_dmabuf_textures: Vec<&ImportedClientTexture> = synced
            .active_dmabuf_ids
            .iter()
            .filter_map(|&id| self.dmabuf_cache.get(id))
            .collect();
        let active_dmabuf_count = active_dmabuf_textures.len();
        let submitted_command_buffers =
            submit_stage_b_commands(ctx, encoder.finish(), &active_dmabuf_textures, hooks)?;
        Ok(StageBFrameReport {
            dirty_panels_encoded,
            scene_passes_encoded,
            blur_stats: BlurPassStats {
                output_pixels: u64::from(phys_size.0) * u64::from(phys_size.1),
                ..BlurPassStats::default()
            },
            compositor_stats: self.compositor.stats(),
            active_dmabuf_count,
            used_intermediate_blur_target: used_intermediate,
            submitted_command_buffers,
        })
    }

    fn prepare_and_encode_locked_scene(
        &mut self,
        state_and_panels: (&mut KylverState, &MemfdPanelHost),
        encoder: &mut wgpu::CommandEncoder,
        ctx_in: (
            &OutputSceneViewport,
            &OutputHdrFrameState,
            &mut SpecialFrameTarget<'_>,
            Option<&WlSurface>,
            Option<PanelId>,
        ),
    ) -> Result<(SyncedSurfaceBuffers, usize, bool), GpuError> {
        let (state, panel_host_ref) = state_and_panels;
        let (viewport, hdr_ctx, target, committed_lock_surface, lock_rune_panel_id) = ctx_in;
        let ctx = panel_host_ref.context();
        let active_lock_client = state.session_lock.active_client_id();
        let include_cursor = target.options.include_cursor;
        let software_cursor_metrics = self.resolve_lock_software_cursor(
            ctx,
            state,
            (
                include_cursor,
                active_lock_client.as_ref(),
                viewport.scene_scale,
            ),
        )?;
        let lock_cursor_surface =
            active_lock_cursor_surface(state, active_lock_client.as_ref(), include_cursor);
        let non_rune_lock = lock_rune_panel_id
            .is_none()
            .then_some(committed_lock_surface)
            .flatten();
        let synced = self.sync_lock_surface_buffers(
            ctx,
            state,
            (non_rune_lock, lock_cursor_surface.as_ref()),
        );
        let pending_items = Self::build_locked_scene_items(
            state,
            panel_host_ref,
            viewport,
            hdr_ctx,
            LockFrameItemsCtx {
                lock_rune_panel_id,
                committed_lock_surface,
                active_lock_client: active_lock_client.as_ref(),
                lock_cursor_surface: lock_cursor_surface.as_ref(),
                software_cursor_metrics,
                synced: &synced,
            },
        );
        let (scene_passes_encoded, used_intermediate) = self.encode_locked_passes(
            panel_host_ref,
            encoder,
            (viewport, hdr_ctx, target, &pending_items),
        )?;
        Ok((synced, scene_passes_encoded, used_intermediate))
    }

    pub(super) fn render_locked_output_frame_into_view_inner(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        mut target: SpecialFrameTarget<'_>,
    ) -> Result<StageBFrameReport, GpuError> {
        let max_tex_dim = panel_host
            .context()
            .device()
            .limits()
            .max_texture_dimension_2d
            .max(1);
        let viewport = OutputSceneViewport::resolve(state, target.spec, max_tex_dim);

        self.compositor.begin_frame();
        self.backdrop_blur.begin_frame();

        let mut encoder =
            panel_host
                .context()
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kylver-stage-b-locked-frame-encoder"),
                });
        let (committed_lock_surface, dirty_panels_encoded, lock_rune_panel_id) = self
            .sync_lock_frame_surfaces(
                state,
                panel_host,
                (&mut encoder, viewport.scene_output_id),
            )?;

        let hdr_ctx = OutputHdrFrameState::resolve(state, target.spec, target.is_offscreen_capture);
        let panel_host_ref: &MemfdPanelHost = &*panel_host;
        let (synced, scene_passes_encoded, used_intermediate) = self
            .prepare_and_encode_locked_scene(
                (state, panel_host_ref),
                &mut encoder,
                (
                    &viewport,
                    &hdr_ctx,
                    &mut target,
                    committed_lock_surface.as_ref(),
                    lock_rune_panel_id,
                ),
            )?;
        self.finish_and_submit_locked_frame(
            (panel_host_ref.context(), encoder),
            &synced,
            (
                target.hooks,
                dirty_panels_encoded,
                scene_passes_encoded,
                used_intermediate,
                viewport.scene_phys_size,
            ),
        )
    }
}
