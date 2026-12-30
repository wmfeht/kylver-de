// SPDX-License-Identifier: MIT

use kylver_core::{Rect, SessionLockPhase};
use kylver_gpu::wgpu;
use kylver_gpu::{
    BlurPassStats, GpuError, ImportedClientTexture, MemfdPanelHost, PanelId, SceneFrame, SceneItem,
    SceneLoadOp, SceneQuad, SceneResources, SceneTextureKey, VulkanHostContext,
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
    render_frame_prep::{collect_surface_tree_icc_digests, sync_icc_digests},
    targets::{
        encode_hdr_resolve_pass_inner, return_stage2_hdr_target, select_stage2_hdr_target,
        submit_stage_b_commands,
    },
    types::{
        OutputRenderTargetSpec, StageBFrameReport, StageBRenderOptions, StageBSubmitHooks,
        SyncedSurfaceBuffers,
    },
};

const LOCK_CLEAR_COLOR: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

pub(super) struct SpecialFrameTarget<'a> {
    pub(super) view: &'a wgpu::TextureView,
    pub(super) format: wgpu::TextureFormat,
    pub(super) spec: OutputRenderTargetSpec,
    pub(super) options: StageBRenderOptions,
    pub(super) hooks: StageBSubmitHooks<'a>,
    pub(super) hdr_scene_target: Option<&'a mut Option<super::targets::HdrSceneRing>>,
    pub(super) is_offscreen_capture: bool,
}

impl SpecialFrameTarget<'_> {
    pub(super) fn record_draws(&mut self, state: &KylverState, items: &[SceneItem<'_>]) {
        if let StageBSubmitHooks::Scanout(scanout) = &mut self.hooks
            && let Some(contents) = scanout.contents.as_deref_mut()
        {
            contents.record_draws(state, items);
        }
    }
}

pub(crate) fn collect_lock_icc_digests(
    lock_surface: Option<&WlSurface>,
    lock_cursor_surface: Option<&WlSurface>,
) -> Vec<[u8; 32]> {
    let mut digests = Vec::new();
    if let Some(lock_wl) = lock_surface {
        collect_surface_tree_icc_digests(lock_wl, &mut digests);
    }
    if let Some(cursor_wl) = lock_cursor_surface {
        collect_surface_tree_icc_digests(cursor_wl, &mut digests);
    }
    digests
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

fn powered_off_lock_surface_ids(
    state: &KylverState,
    active_output: kylver_core::OutputId,
) -> Vec<ObjectId> {
    state
        .session_lock
        .live_surfaces()
        .filter(|entry| {
            entry.output_id != active_output
                && state.session_lock.is_output_powered_off(entry.output_id)
        })
        .map(|entry| entry.lock_surface.wl_surface().id())
        .collect()
}

fn sync_single_lock_rune_surface(
    state: &mut KylverState,
    panel_host: &mut MemfdPanelHost,
    encoder: &mut wgpu::CommandEncoder,
    target: (&ObjectId, bool, &mut Vec<(PanelId, u32, u32)>),
) -> (usize, Option<PanelId>, bool) {
    let (surface_id, require_pending, deferred_dones) = target;
    let Some(record) = state.rune_surfaces.surface_mut(surface_id) else {
        return (0, None, false);
    };
    if (require_pending && record.pending_commit.is_none())
        || should_skip_rune_surface(record, panel_host)
    {
        return (0, None, false);
    }
    match sync_single_memfd_target(record, panel_host, encoder, deferred_dones) {
        Ok(dirty) => {
            let ready_id = panel_host
                .panel(record.id)
                .is_some_and(|panel| {
                    panel.texture_view().is_some() && panel.last_frame_seq().is_some()
                })
                .then_some(record.id);
            (dirty, ready_id, false)
        }
        Err(GpuError::DeviceLost) => (0, None, true),
        Err(_) => (0, None, false),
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

    fn sync_and_encode_lock_rune_surface(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        sync_ctx: (&mut wgpu::CommandEncoder, Option<&ObjectId>, &[ObjectId]),
    ) -> Result<(usize, Option<PanelId>), GpuError> {
        let (encoder, lock_surface_id, powered_off_ids) = sync_ctx;
        self.reclaim_dead_lock_rune_surfaces(state, panel_host);

        let mut deferred_dones: Vec<(PanelId, u32, u32)> = Vec::new();
        let mut dirty_encoded = 0_usize;
        let mut resolved_panel_id = None;
        let mut device_lost = false;

        if let Some(surface_id) = lock_surface_id {
            let (dirty, panel_id, lost) = sync_single_lock_rune_surface(
                state,
                panel_host,
                encoder,
                (surface_id, false, &mut deferred_dones),
            );
            dirty_encoded += dirty;
            resolved_panel_id = panel_id;
            device_lost = lost;
        }
        if !device_lost {
            for surface_id in powered_off_ids {
                let (dirty, _, lost) = sync_single_lock_rune_surface(
                    state,
                    panel_host,
                    encoder,
                    (surface_id, true, &mut deferred_dones),
                );
                dirty_encoded += dirty;
                if lost {
                    device_lost = true;
                    break;
                }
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
        let (scene_format, use_intermediate, use_slot_hdr, taken_intermediate) = if hdr_ctx
            .uses_hdr_scene
        {
            let sel = select_stage2_hdr_target(
                &mut self.intermediate_target,
                target.hdr_scene_target.as_deref_mut(),
                &mut self.next_target_generation,
                ctx,
                viewport,
                target.format,
                true,
            );
            (
                sel.scene_format,
                sel.use_intermediate,
                sel.use_slot_hdr,
                sel.taken,
            )
        } else {
            let use_inter =
                viewport.mirror_letterbox.is_some() || viewport.active_color_matrix.is_some();
            let taken = use_inter.then(|| {
                super::targets::TakenStage2Target::Pooled(self.take_or_create_intermediate_target(
                    ctx,
                    viewport.scene_phys_size,
                    target.format,
                ))
            });
            (target.format, use_inter, false, taken)
        };
        let active_view = taken_intermediate
            .as_ref()
            .map_or(target.view, super::targets::TakenStage2Target::view);
        let hdr_slot = hdr_ctx
            .uses_hdr_scene
            .then(|| {
                taken_intermediate
                    .as_ref()
                    .and_then(super::targets::TakenStage2Target::hdr_slot)
                    .and_then(super::targets::HdrSceneSlot::exported)
                    .cloned()
            })
            .flatten();
        if let Some(ref s) = hdr_slot {
            let _ = kylver_gpu::record_hdr_scene_acquire(ctx, encoder, s);
        }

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
        let Some(inter) = taken_intermediate else {
            pass_res?;
            return Ok((1, use_intermediate));
        };
        let resolve_res = if hdr_ctx.uses_hdr_scene {
            let res = pass_res.and_then(|()| {
                encode_hdr_resolve_pass_inner(
                    &mut self.hdr_output_pass,
                    (ctx, encoder),
                    (hdr_ctx, viewport, hdr_ctx.capture_sdr_white_nits),
                    (inter.source_ref(), target.view, target.format, None),
                )
            });
            if let Some(ref s) = hdr_slot {
                let _ = kylver_gpu::record_hdr_scene_release(ctx, encoder, s);
            }
            return_stage2_hdr_target(
                &mut self.intermediate_target,
                target.hdr_scene_target.as_deref_mut(),
                use_slot_hdr,
                inter,
            );
            res
        } else {
            let super::targets::TakenStage2Target::Pooled(inter) = inter else {
                return Ok((1, use_intermediate));
            };
            if let Err(err) = pass_res {
                self.intermediate_target = Some(inter);
                return Err(err);
            }
            self.resolve_locked_intermediate((ctx, encoder), (viewport, target), inter)
                .map(|()| 1)
        };
        Ok((1 + resolve_res?, use_intermediate))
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
        let is_locked = state.core.session_lock_phase() == SessionLockPhase::Locked;
        let committed_lock_surface = is_locked
            .then(|| {
                state
                    .session_lock
                    .committed_surface_for_output(scene_output_id)
                    .map(|entry| entry.lock_surface.wl_surface().clone())
            })
            .flatten();
        let powered_off_ids = if is_locked {
            powered_off_lock_surface_ids(state, scene_output_id)
        } else {
            Vec::new()
        };
        let active_lock_id = committed_lock_surface.as_ref().map(Resource::id);
        let (dirty_panels_encoded, lock_rune_panel_id) =
            if active_lock_id.is_some() || !powered_off_ids.is_empty() {
                self.sync_and_encode_lock_rune_surface(
                    state,
                    panel_host,
                    (encoder, active_lock_id.as_ref(), &powered_off_ids),
                )?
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
            submit_stage_b_commands(ctx, encoder, &active_dmabuf_textures, hooks)?;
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
        if state.color_management.has_icc_profiles() {
            let digests = collect_lock_icc_digests(non_rune_lock, lock_cursor_surface.as_ref());
            sync_icc_digests(&mut self.compositor, ctx, state, digests);
        }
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
        target.record_draws(state, &pending_items);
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
        target: SpecialFrameTarget<'_>,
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
        if let super::types::StageBSubmitHooks::Scanout(ref scanout) = target.hooks
            && let Some(acquire_slot) = scanout.acquire_slot
        {
            let _ = kylver_gpu::record_scanout_acquire(
                panel_host.context(),
                &mut encoder,
                acquire_slot,
            );
        }
        let result =
            self.encode_and_submit_locked_frame(state, panel_host, (encoder, viewport, target));
        let panel_guards = panel_host.take_pending_submit_guards();
        let ssd_guards = self.compositor.take_pending_submit_guards();
        if result.is_ok() {
            for guard in panel_guards.into_iter().chain(ssd_guards) {
                guard.settle_submitted();
            }
        }
        result
    }

    fn encode_and_submit_locked_frame(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        frame: (
            wgpu::CommandEncoder,
            OutputSceneViewport,
            SpecialFrameTarget<'_>,
        ),
    ) -> Result<StageBFrameReport, GpuError> {
        let (mut encoder, viewport, mut target) = frame;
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
