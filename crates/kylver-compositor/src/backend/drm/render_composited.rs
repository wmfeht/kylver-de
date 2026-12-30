// SPDX-License-Identifier: MIT

use kylver_gpu::wgpu;
use std::{
    os::fd::{AsFd, OwnedFd},
    sync::Arc,
    time::Instant,
};

use kylver_core::Rect;
use kylver_gpu::{
    AcquireSyncHandle, GpuError, OutputTransform, ReleaseSyncHandle, ScanoutSlot,
    encode_scanout_release,
};
use smithay::{
    backend::{
        allocator::{Slot, dmabuf::AsDmabuf, gbm::GbmBuffer},
        drm::PlaneDamageClips,
    },
    reexports::drm::control::framebuffer,
};
use tracing::warn;

use super::{
    buffers::{ensure_slot_framebuffer, import_dmabuf_into_scanout_swapchain},
    cursor_plan::{is_drm_error_busy, is_drm_error_inactive},
    explicit_sync::{
        attach_release_sync_fd_to_clients, collect_composited_sync_batch_for_output,
        signal_all_client_releases,
    },
    hdr::{
        commit::{
            UnifiedModesetCommitParams, UnifiedModesetError, UnifiedModesetFailureAction,
            handle_unified_modeset_failure, submit_unified_modeset_commit,
        },
        expected_scanout_wgpu_format,
    },
    implicit_sync::{
        CompositedSyncBatch, ImplicitDmabufSync, attach_release_sync_fd_to_implicit_dmabufs,
        import_scanout_slot_write_fence, prepare_batch_acquire_waits,
    },
    planes::{
        CompositedPlanesSpec, PrimaryDamageClipTarget, build_primary_plane_damage_clips,
        queue_composited_planes, queue_hdr_composited_planes,
    },
    render::CompositedRenderContext,
    runtime::{
        CompositedFrameError, DrmOutputSlot, DrmRuntime, PresentedBuffer, PresentedFrame,
        has_calibration_shader_override, slot_frame_interval,
    },
    transforms::resolve_plane_transform_for_buffer,
    vrr::VrrCommitPlan,
};
use crate::{
    backend::{
        damage::OutputFrameDamagePlan,
        scene::{
            FrameRenderTarget, OutputRenderTargetSpec, OutputTargetEncoding, StageBDamageHook,
            StageBExplicitSyncBatch, StageBExplicitSyncOutcome, StageBRenderOptions,
            StageBScanoutSubmission,
        },
    },
    image_capture::{AsyncCaptureContext, CaptureSourcePin},
    presentation::PendingPresentationFeedbacks,
    syncobj::SurfaceSyncPoints,
};

pub(super) fn slot_capture_work_flags(rt: &DrmRuntime, slot: &DrmOutputSlot) -> (bool, bool) {
    let is_primary_capture_slot = rt
        .state
        .primary_output()
        .is_some_and(|p| p.id == slot.output_id);
    let can_pin = rt.pinned_slots.can_accept_new_pin(slot.output_id);
    let has_slot_capture = rt
        .state
        .capture
        .has_output_reusing_work_due(slot.output_id, is_primary_capture_slot)
        || (can_pin
            && rt
                .state
                .has_due_output_image_copy_captures_for_output(slot.output_id));
    (is_primary_capture_slot, has_slot_capture)
}

pub(super) fn slot_include_software_cursor(
    slot: &DrmOutputSlot,
    pointer_on_this_output: bool,
) -> bool {
    if slot.hw_cursor.is_active() {
        false
    } else if slot.mirror_of.is_some() {
        true
    } else {
        pointer_on_this_output
    }
}

pub(super) fn build_slot_render_target_spec(
    slot: &DrmOutputSlot,
    logical_rect: Rect,
    physical_size: (u32, u32),
) -> OutputRenderTargetSpec {
    build_slot_render_target_spec_with_swap_rb(slot, logical_rect, physical_size, false)
}

pub(super) fn build_slot_render_target_spec_with_swap_rb(
    slot: &DrmOutputSlot,
    logical_rect: Rect,
    physical_size: (u32, u32),
    hdr_swap_rb: bool,
) -> OutputRenderTargetSpec {
    OutputRenderTargetSpec {
        output_id: slot.output_id,
        logical_rect,
        physical_size,
        scale: slot.scale_f32(),
        transform: OutputTransform::from_quarter_turns(slot.transform),
        mirror_source: slot.mirror_of,
        color_matrix: if slot.hdr_enabled {
            None
        } else {
            slot.shader_ctm.map(|ctm| ctm.to_f32_array())
        },
        target_encoding: if slot.hdr_enabled {
            OutputTargetEncoding::HdrPqScanout
        } else {
            OutputTargetEncoding::SdrSrgb
        },
        hdr_swap_rb: slot.hdr_enabled && hdr_swap_rb,
    }
}

pub(super) fn render_composited_dmabuf_frame_for_slot(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    ctx: CompositedRenderContext,
) -> Result<bool, CompositedFrameError> {
    let res = if slot.gpu_node != rt.primary_node {
        super::cross_gpu::render_composited_cross_gpu_frame_for_slot(rt, slot, ctx).map(|()| false)
    } else {
        render_primary_dmabuf_frame_for_slot(rt, slot, ctx)
    };
    match &res {
        Ok(_) => slot.cross_gpu.pending_foreign_copy_sync_fds.clear(),
        Err(CompositedFrameError::DeviceLost) => {
            super::cross_gpu::cancel_pending_foreign_acquire_waits(
                &mut rt.explicit_sync,
                &mut slot.cross_gpu.pending_foreign_acquire_waits,
            );
            slot.cross_gpu.pending_foreign_copy_sync_fds.clear();
        }
        Err(_) => {
            super::cross_gpu::cancel_pending_foreign_acquire_waits(
                &mut rt.explicit_sync,
                &mut slot.cross_gpu.pending_foreign_acquire_waits,
            );
            super::cross_gpu::drain_and_wait_foreign_copy_sync_fds(
                &mut slot.cross_gpu.pending_foreign_copy_sync_fds,
            );
        }
    }
    res
}

fn prepare_primary_dmabuf_sync_handles(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    sync_batch: &CompositedSyncBatch,
    need_release_sync: bool,
) -> Result<(Vec<AcquireSyncHandle>, Option<ReleaseSyncHandle>), CompositedFrameError> {
    let (mut acquire_waits, release_signal) =
        match prepare_dmabuf_sync_handles(rt, sync_batch, need_release_sync) {
            Ok(handles) => handles,
            Err(err) => {
                super::cross_gpu::cancel_pending_foreign_acquire_waits(
                    &mut rt.explicit_sync,
                    &mut slot.cross_gpu.pending_foreign_acquire_waits,
                );
                return Err(err);
            }
        };
    acquire_waits.append(&mut slot.cross_gpu.pending_foreign_acquire_waits);
    Ok((acquire_waits, release_signal))
}

fn render_primary_dmabuf_frame_for_slot(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    ctx: CompositedRenderContext,
) -> Result<bool, CompositedFrameError> {
    let (gbm_slot, fb_handle, slot_key) = acquire_gbm_slot_and_fb(rt, slot)?;
    let gbm_slot = Arc::new(gbm_slot);
    let output_u32 = slot.physical_size_u32();
    ensure_scanout_slot_imported(rt, slot, (&gbm_slot, slot_key, output_u32))?;

    let scene_output_id = slot.mirror_of.unwrap_or(slot.output_id);
    let sync_batch = collect_composited_sync_batch_for_output(
        &rt.state,
        scene_output_id,
        ctx.pointer_on_this_output,
    );
    let (is_primary_capture_slot, had_capture_work) = slot_capture_work_flags(rt, slot);
    let need_release_sync = rt.explicit_sync.is_explicit();

    let (acquire_waits, release_signal) =
        prepare_primary_dmabuf_sync_handles(rt, slot, &sync_batch, need_release_sync)?;
    let include_cursor = !rt
        .state
        .hdr_store
        .calibration()
        .has_active_patch(slot.output_id)
        && slot_include_software_cursor(slot, ctx.pointer_on_this_output);
    let separate_capture_ctx = had_capture_work
        && slot.hdr_enabled
        && slot.mirror_of.is_none()
        && rt.scene.ensure_capture_context(rt.panel_host.context());
    let (mut sync_outcome, damage_plan) = render_scene_into_scanout_slot(
        rt,
        slot,
        &sync_batch.explicit,
        SceneSlotRenderArgs {
            slot_key,
            output_u32,
            logical_rect: ctx.logical_rect,
            include_cursor,
            had_capture_work: had_capture_work && !separate_capture_ctx,
            acquire_waits,
            release_signal,
        },
    )?;
    let remaining_sync_batch = run_primary_dmabuf_capture_if_needed(
        rt,
        slot,
        PrimaryCaptureExecArgs {
            had_capture_work,
            separate_capture_ctx,
            damage_plan: damage_plan.as_ref(),
            sync_outcome: &mut sync_outcome,
            sync_batch,
            post: PostCaptureArgs {
                slot_key,
                gbm_slot: &gbm_slot,
                output_u32,
                include_cursor,
                is_primary_capture_slot,
                need_release_sync,
            },
        },
    )?;
    let in_fence =
        resolve_dmabuf_in_fence(rt, (slot, &gbm_slot), sync_outcome, remaining_sync_batch);
    super::foreign_surface_sync::flush_pending_foreign_r_done(rt, slot, in_fence.as_ref());
    let commit = DmabufCommitArgs {
        gbm_slot,
        fb_handle,
        output_u32,
        in_fence,
        damage_plan,
        capture_damage_applied: had_capture_work,
    };
    submit_and_finalize_dmabuf_slot(rt, slot, ctx, commit).map(|()| had_capture_work)
}

pub(super) fn acquire_gbm_slot_and_fb(
    rt: &DrmRuntime,
    slot: &mut DrmOutputSlot,
) -> Result<(Slot<GbmBuffer>, framebuffer::Handle, u64), CompositedFrameError> {
    let gpu = rt.gpu_active(slot.gpu_node).ok_or_else(|| {
        CompositedFrameError::FallbackToCpu("owning DRM GPU is not active".to_owned())
    })?;
    let exporter = gpu.exporter.as_ref().ok_or_else(|| {
        CompositedFrameError::FallbackToCpu("DRM device has no GBM framebuffer exporter".to_owned())
    })?;
    let gbm_slot = slot
        .gbm_swapchain
        .as_mut()
        .ok_or_else(|| {
            CompositedFrameError::FallbackToCpu("output has no GBM scanout swapchain".to_owned())
        })?
        .acquire()
        .map_err(|err| {
            CompositedFrameError::FallbackToCpu(format!("GBM swapchain acquire failed: {err}"))
        })?
        .ok_or_else(|| {
            CompositedFrameError::RetryLater("all GBM scanout swapchain slots are busy".to_owned())
        })?;
    let fb_handle = ensure_slot_framebuffer(
        &gbm_slot,
        exporter,
        &gpu.drm_fd,
        slot.scanout_config.use_opaque,
    )
    .map_err(|err| {
        CompositedFrameError::FallbackToCpu(format!("GBM slot framebuffer export failed: {err}"))
    })?;
    let slot_key = u64::from(u32::from(fb_handle));
    Ok((gbm_slot, fb_handle, slot_key))
}

fn ensure_scanout_slot_imported(
    rt: &DrmRuntime,
    slot: &mut DrmOutputSlot,
    target: (&Slot<GbmBuffer>, u64, (u32, u32)),
) -> Result<(), CompositedFrameError> {
    let (gbm_slot, slot_key, output_u32) = target;
    let expected_format = expected_scanout_wgpu_format(slot.hdr_enabled);
    let needs_import = slot.scanout_swapchain.get_slot(slot_key).is_none_or(|s| {
        s.width() != output_u32.0
            || s.height() != output_u32.1
            || s.format() != expected_format
            || (s.swaps_red_blue() && !slot.hdr_enabled)
    });
    if !needs_import {
        return Ok(());
    }
    slot.damage_tracker.invalidate_slot(slot_key);
    let dmabuf = gbm_slot.export().map_err(|err| {
        CompositedFrameError::FallbackToCpu(format!("GBM slot DMA-BUF export failed: {err}"))
    })?;
    import_dmabuf_into_scanout_swapchain(
        &mut slot.scanout_swapchain,
        rt.panel_host.context(),
        slot_key,
        &dmabuf,
        slot.hdr_enabled,
    )
    .map(|_| ())
    .map_err(|err| match err {
        GpuError::DeviceLost => CompositedFrameError::DeviceLost,
        other => {
            CompositedFrameError::FallbackToCpu(format!("ScanoutSwapchain import failed: {other}"))
        }
    })
}

fn prepare_dmabuf_sync_handles(
    rt: &mut DrmRuntime,
    sync_batch: &CompositedSyncBatch,
    need_release_sync: bool,
) -> Result<(Vec<AcquireSyncHandle>, Option<ReleaseSyncHandle>), CompositedFrameError> {
    let client_syncs = &sync_batch.explicit;
    let acquire_waits = match prepare_batch_acquire_waits(&mut rt.explicit_sync, sync_batch) {
        Ok(waits) => waits,
        Err(GpuError::DeviceLost) => {
            signal_all_client_releases(client_syncs);
            return Err(CompositedFrameError::DeviceLost);
        }
        Err(_) => Vec::new(),
    };
    if !need_release_sync {
        return Ok((acquire_waits, None));
    }
    match rt.explicit_sync.prepare_release_sync() {
        Ok(handle) => Ok((acquire_waits, Some(handle))),
        Err(GpuError::DeviceLost) => {
            for handle in acquire_waits {
                rt.explicit_sync.cancel_acquire(handle);
            }
            signal_all_client_releases(client_syncs);
            Err(CompositedFrameError::DeviceLost)
        }
        Err(err) => {
            warn!(
                error = %err,
                "prepare_release_sync failed; will fall back to device poll before KMS flip"
            );
            Ok((acquire_waits, None))
        }
    }
}

fn split_post_capture_client_syncs(
    sync_batch: CompositedSyncBatch,
    outcome: StageBExplicitSyncOutcome,
    on_sync_fd: impl FnOnce(OwnedFd, CompositedSyncBatch),
    on_already_signaled: impl FnOnce(CompositedSyncBatch),
) -> Option<CompositedSyncBatch> {
    match outcome {
        StageBExplicitSyncOutcome::SyncFd(client_fd) => {
            on_sync_fd(client_fd, sync_batch);
            None
        }
        StageBExplicitSyncOutcome::AlreadySignaled => {
            on_already_signaled(sync_batch);
            None
        }
        StageBExplicitSyncOutcome::NotSignaled => Some(sync_batch),
    }
}

fn unreleased_client_syncs(remaining: Option<&CompositedSyncBatch>) -> &[SurfaceSyncPoints] {
    remaining.map_or(&[][..], |b| b.explicit.as_slice())
}

fn release_clients_after_scene_render(
    rt: &mut DrmRuntime,
    sync_batch: CompositedSyncBatch,
    outcome: StageBExplicitSyncOutcome,
) -> Option<CompositedSyncBatch> {
    split_post_capture_client_syncs(
        sync_batch,
        outcome,
        |client_fd, batch| {
            attach_release_sync_fd_to_clients(
                &mut rt.pending_release_syncs,
                batch.explicit,
                &client_fd,
            );
            attach_release_sync_fd_to_implicit_dmabufs(
                &rt.loop_handle,
                &mut rt.pending_release_syncs,
                batch.implicit,
                &client_fd,
            );
        },
        |batch| {
            signal_all_client_releases(&batch.explicit);
            drop_implicit_dmabufs(batch.implicit);
        },
    )
}

struct SceneSlotRenderArgs {
    slot_key: u64,
    output_u32: (u32, u32),
    logical_rect: Rect,
    include_cursor: bool,
    had_capture_work: bool,
    acquire_waits: Vec<AcquireSyncHandle>,
    release_signal: Option<ReleaseSyncHandle>,
}

fn render_scene_into_scanout_slot(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    client_syncs: &[SurfaceSyncPoints],
    args: SceneSlotRenderArgs,
) -> Result<(StageBExplicitSyncOutcome, Option<OutputFrameDamagePlan>), CompositedFrameError> {
    let scanout_slot = slot
        .scanout_swapchain
        .get_slot(args.slot_key)
        .ok_or_else(|| {
            CompositedFrameError::FallbackToCpu(
                "ScanoutSwapchain slot missing after presence check".to_owned(),
            )
        })?;
    let target_spec = build_slot_render_target_spec_with_swap_rb(
        slot,
        args.logical_rect,
        args.output_u32,
        scanout_slot.swaps_red_blue(),
    );
    let scanout_source_key = Some((args.slot_key, scanout_slot.generation()));
    let mut sync_outcome = StageBExplicitSyncOutcome::NotSignaled;
    let mut damage_plan: Option<OutputFrameDamagePlan> = None;

    std::mem::swap(&mut rt.scene.backdrop_blur, &mut slot.backdrop_blur);
    let request = FrameRenderTarget::new(
        scanout_slot.view(),
        Some(scanout_slot.texture()),
        scanout_slot.format(),
    )
    .output(
        target_spec,
        StageBRenderOptions {
            include_cursor: args.include_cursor,
            exclude_capture_ui: false,
            only_window: None,
            target_source_key: scanout_source_key,
        },
    )
    .with_scanout(StageBScanoutSubmission {
        contents: Some(&mut slot.rendered),
        acquire_slot: Some(scanout_slot),
        release_slot: (!args.had_capture_work).then_some(scanout_slot),
        explicit_sync: Some(StageBExplicitSyncBatch {
            pool: &mut rt.explicit_sync,
            waits: args.acquire_waits,
            signal: args.release_signal,
            outcome: &mut sync_outcome,
        }),
        damage: Some(StageBDamageHook {
            tracker: &slot.damage_tracker,
            slot_key: args.slot_key,
            plan_out: &mut damage_plan,
        }),
    })
    .with_hdr_scene_target(&mut slot.hdr_scene_target);
    let render_res = rt
        .scene
        .render_frame(&mut rt.state, &mut rt.panel_host, request);
    std::mem::swap(&mut rt.scene.backdrop_blur, &mut slot.backdrop_blur);
    rt.wgpu_maintenance.mark_dirty();

    if let Err(err) = render_res {
        return Err(handle_dmabuf_render_error(rt, slot, client_syncs, err));
    }
    Ok((sync_outcome, damage_plan))
}

fn handle_dmabuf_render_error(
    rt: &DrmRuntime,
    slot: &mut DrmOutputSlot,
    client_syncs: &[SurfaceSyncPoints],
    err: GpuError,
) -> CompositedFrameError {
    slot.damage_tracker.invalidate_full();
    match err {
        GpuError::DeviceLost => {
            signal_all_client_releases(client_syncs);
            CompositedFrameError::DeviceLost
        }
        other => {
            // `render_output_frame_into_view_with_scanout` may have already submitted `scene_cmd`
            // (sampling client DMA-BUFs) before explicit-sync export failed; wait for GPU
            // completion so clients cannot reuse buffers while the GPU is still reading them.
            wait_wgpu_idle(rt);
            signal_all_client_releases(client_syncs);
            CompositedFrameError::RetryLater(format!("Stage B scene render failed: {other}"))
        }
    }
}

struct PrimaryCaptureExecArgs<'a> {
    had_capture_work: bool,
    separate_capture_ctx: bool,
    damage_plan: Option<&'a OutputFrameDamagePlan>,
    sync_outcome: &'a mut StageBExplicitSyncOutcome,
    sync_batch: CompositedSyncBatch,
    post: PostCaptureArgs<'a>,
}

fn run_primary_dmabuf_capture_if_needed(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    args: PrimaryCaptureExecArgs<'_>,
) -> Result<Option<CompositedSyncBatch>, CompositedFrameError> {
    if !args.had_capture_work {
        return Ok(Some(args.sync_batch));
    }
    apply_composited_frame_capture_damage(rt, &slot.name, slot.output_id, args.damage_plan);
    if args.separate_capture_ctx {
        let scene_done_fd = match args.sync_outcome {
            StageBExplicitSyncOutcome::SyncFd(fd) => {
                smithay::reexports::rustix::io::fcntl_dupfd_cloexec(fd.as_fd(), 0).ok()
            }
            StageBExplicitSyncOutcome::AlreadySignaled | StageBExplicitSyncOutcome::NotSignaled => {
                None
            }
        };
        rt.scene.set_pending_tap_acquire_fd(scene_done_fd);
        if let Some(scanout_slot_arc) = slot.scanout_swapchain.get_slot_arc(args.post.slot_key) {
            run_slot_wgpu_capture_pass(rt, slot, &scanout_slot_arc, &args.post);
        }
        let _ = rt.scene.take_pending_tap_acquire_fd();
        return Ok(Some(args.sync_batch));
    }
    let prev_outcome = std::mem::replace(args.sync_outcome, StageBExplicitSyncOutcome::NotSignaled);
    let remaining = release_clients_after_scene_render(rt, args.sync_batch, prev_outcome);
    let unreleased_clients = unreleased_client_syncs(remaining.as_ref());
    *args.sync_outcome = run_post_capture_dmabuf_release(rt, slot, unreleased_clients, args.post)?;
    Ok(remaining)
}

struct PostCaptureArgs<'a> {
    slot_key: u64,
    gbm_slot: &'a Arc<Slot<GbmBuffer>>,
    output_u32: (u32, u32),
    include_cursor: bool,
    is_primary_capture_slot: bool,
    need_release_sync: bool,
}

fn run_post_capture_dmabuf_release(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    unreleased_client_syncs: &[SurfaceSyncPoints],
    args: PostCaptureArgs<'_>,
) -> Result<StageBExplicitSyncOutcome, CompositedFrameError> {
    let scanout_slot_arc = slot
        .scanout_swapchain
        .get_slot_arc(args.slot_key)
        .ok_or_else(|| {
            CompositedFrameError::FallbackToCpu(
                "ScanoutSwapchain slot missing before post-capture release".to_owned(),
            )
        })?;
    run_slot_wgpu_capture_pass(rt, slot, &scanout_slot_arc, &args);
    let post_capture_signal =
        prepare_post_capture_release_signal(rt, unreleased_client_syncs, args.need_release_sync)?;
    let was_defined = scanout_slot_arc.has_defined_contents();
    let post_capture_release = encode_scanout_release(rt.panel_host.context(), &scanout_slot_arc);
    let res = submit_post_capture_release(
        rt,
        slot,
        unreleased_client_syncs,
        (post_capture_release, post_capture_signal),
    );
    if res.is_err()
        && let Some(s) = slot.scanout_swapchain.get_slot(args.slot_key)
    {
        s.rollback_contents_defined(was_defined);
    }
    res
}

fn run_slot_wgpu_capture_pass(
    rt: &mut DrmRuntime,
    slot: &DrmOutputSlot,
    scanout_slot_arc: &Arc<ScanoutSlot>,
    args: &PostCaptureArgs<'_>,
) {
    let sdr_has_cal_override = !slot.hdr_enabled
        && has_calibration_shader_override(&rt.state, slot.output_id, slot.hdr_enabled);
    let used_scanout_target = !slot.hdr_enabled
        && !sdr_has_cal_override
        && (scanout_slot_arc.supports_copy_src() || scanout_slot_arc.supports_sampling());
    let hdr_slot = if slot.hdr_enabled && slot.mirror_of.is_none() {
        slot.hdr_scene_target
            .as_ref()
            .and_then(crate::backend::scene::HdrSceneRing::current)
    } else {
        None
    };
    let rendered_target = if let Some(hdr) = hdr_slot {
        Some((hdr.texture(), hdr.format(), (hdr.width(), hdr.height())))
    } else if used_scanout_target {
        Some((
            scanout_slot_arc.texture(),
            scanout_slot_arc.format(),
            args.output_u32,
        ))
    } else {
        None
    };
    let source_pin =
        if let Some(exported) = hdr_slot.and_then(crate::backend::scene::HdrSceneSlot::exported) {
            Some(CaptureSourcePin::new_hdr(
                slot.output_id,
                exported.slot_key(),
                Arc::clone(exported),
            ))
        } else {
            used_scanout_target.then(|| {
                CaptureSourcePin::new(
                    slot.output_id,
                    args.slot_key,
                    Arc::clone(scanout_slot_arc),
                    Arc::clone(args.gbm_slot),
                )
            })
        };
    let hdr_plane = hdr_slot
        .filter(|_| rt.scene.has_capture_context())
        .and_then(crate::backend::scene::HdrSceneSlot::exported)
        .map(|exported| {
            let db = exported.dmabuf();
            (
                exported.slot_key(),
                db,
                [kylver_gpu::DmabufPlaneDesc {
                    fd: db.as_fd(),
                    offset: db.offset,
                    stride: db.stride,
                }],
            )
        });
    let sdr_plane = (hdr_plane.is_none()
        && used_scanout_target
        && rt.scene.has_capture_context()
        && rt
            .state
            .capture
            .wants_external_dmabuf_source(slot.output_id))
    .then(|| {
        use smithay::backend::allocator::{Buffer as AllocatorBuffer, dmabuf::Dmabuf};
        let dmabuf: Dmabuf = args.gbm_slot.export().ok()?;
        let sz = dmabuf.size();
        let fmt = dmabuf.format();
        Some((
            args.slot_key,
            u32::try_from(sz.w.max(0)).unwrap_or(args.output_u32.0),
            u32::try_from(sz.h.max(0)).unwrap_or(args.output_u32.1),
            fmt.code as u32,
            u64::from(fmt.modifier),
            dmabuf,
        ))
    })
    .flatten();
    let sdr_plane_descs: Vec<kylver_gpu::DmabufPlaneDesc<'_>> = sdr_plane
        .as_ref()
        .map(|(_, _, _, _, _, dmabuf)| {
            dmabuf
                .handles()
                .zip(dmabuf.offsets())
                .zip(dmabuf.strides())
                .take(kylver_gpu::MAX_DMABUF_PLANES)
                .map(|((fd, offset), stride)| kylver_gpu::DmabufPlaneDesc { fd, offset, stride })
                .collect()
        })
        .unwrap_or_default();
    let source_surface = if let Some((cache_key, db, plane)) = hdr_plane.as_ref() {
        let mut src =
            kylver_gpu::CaptureSourceSurface::from_dmabuf(kylver_gpu::CaptureSourceDmabuf {
                cache_key: *cache_key,
                desc: kylver_gpu::ScanoutDmabufDesc {
                    width: db.width,
                    height: db.height,
                    fourcc: db.fourcc,
                    modifier: db.modifier,
                    planes: plane,
                },
                ready_sync_fd: None,
                source_transform: OutputTransform::Normal,
                transfer: kylver_gpu::ScanoutTransfer::Other,
            });
        if let Some(hdr) = hdr_slot {
            src.wgpu_texture = Some((hdr.texture(), hdr.format(), (hdr.width(), hdr.height())));
        }
        Some(src)
    } else if let Some((cache_key, width, height, fourcc, modifier, _)) = sdr_plane.as_ref() {
        let mut src =
            kylver_gpu::CaptureSourceSurface::from_dmabuf(kylver_gpu::CaptureSourceDmabuf {
                cache_key: *cache_key,
                desc: kylver_gpu::ScanoutDmabufDesc {
                    width: *width,
                    height: *height,
                    fourcc: *fourcc,
                    modifier: *modifier,
                    planes: &sdr_plane_descs,
                },
                ready_sync_fd: None,
                source_transform: OutputTransform::Normal,
                transfer: kylver_gpu::ScanoutTransfer::Sdr,
            });
        src.wgpu_texture = Some((
            scanout_slot_arc.texture(),
            scanout_slot_arc.format(),
            args.output_u32,
        ));
        Some(src)
    } else {
        None
    };
    rt.state.process_wgpu_captures_nonblocking_for_output(
        &mut rt.scene,
        &mut rt.panel_host,
        Some(slot.output_id),
        rendered_target,
        args.include_cursor,
        args.is_primary_capture_slot,
        AsyncCaptureContext {
            explicit_sync: Some(&mut rt.explicit_sync),
            source_surface,
            source_pin,
            pinned_slots: Some(&mut rt.pinned_slots),
            skip_outputs: None,
        },
    );
    super::event_loop::register_pending_async_capture_sources(rt);
}

fn prepare_post_capture_release_signal(
    rt: &mut DrmRuntime,
    client_syncs: &[SurfaceSyncPoints],
    need_release_sync: bool,
) -> Result<Option<ReleaseSyncHandle>, CompositedFrameError> {
    if !need_release_sync {
        return Ok(None);
    }
    match rt.explicit_sync.prepare_release_sync() {
        Ok(handle) => Ok(Some(handle)),
        Err(GpuError::DeviceLost) => {
            signal_all_client_releases(client_syncs);
            Err(CompositedFrameError::DeviceLost)
        }
        Err(err) => {
            warn!(
                error = %err,
                "post-capture prepare_release_sync failed; falling back to device poll"
            );
            Ok(None)
        }
    }
}

fn submit_post_capture_release(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    client_syncs: &[SurfaceSyncPoints],
    work: (Option<wgpu::CommandBuffer>, Option<ReleaseSyncHandle>),
) -> Result<StageBExplicitSyncOutcome, CompositedFrameError> {
    let (cmd, post_capture_signal) = work;
    let Some(sig_handle) = post_capture_signal else {
        if let Some(cmd) = cmd {
            let _ = rt.panel_host.context().queue().submit([cmd]);
        }
        return Ok(StageBExplicitSyncOutcome::NotSignaled);
    };

    let requested_signal = !sig_handle.is_noop();
    match rt.explicit_sync.submit_wgpu_with_sync(
        rt.panel_host.context(),
        cmd,
        Vec::new(),
        Some(sig_handle),
    ) {
        Ok(res) => Ok(match res.release_sync_fd {
            Some(fd) => StageBExplicitSyncOutcome::SyncFd(fd),
            None if requested_signal => StageBExplicitSyncOutcome::AlreadySignaled,
            None => StageBExplicitSyncOutcome::NotSignaled,
        }),
        Err(GpuError::DeviceLost) => {
            slot.damage_tracker.invalidate_full();
            signal_all_client_releases(client_syncs);
            Err(CompositedFrameError::DeviceLost)
        }
        Err(err) => {
            warn!(
                error = %err,
                "post-capture staged release sync submit failed; waiting for GPU before retrying frame"
            );
            slot.damage_tracker.invalidate_full();
            wait_wgpu_idle(rt);
            signal_all_client_releases(client_syncs);
            Err(CompositedFrameError::RetryLater(format!(
                "post-capture scanout release submit failed: {err}"
            )))
        }
    }
}

fn resolve_dmabuf_in_fence(
    rt: &mut DrmRuntime,
    slot_and_gbm: (&DrmOutputSlot, &Slot<GbmBuffer>),
    sync_outcome: StageBExplicitSyncOutcome,
    sync_batch: Option<CompositedSyncBatch>,
) -> Option<OwnedFd> {
    let (slot, gbm_slot) = slot_and_gbm;
    let (client_syncs, implicit_dmabufs) = match sync_batch {
        Some(batch) => (batch.explicit, batch.implicit),
        None => (Vec::new(), Vec::new()),
    };
    match sync_outcome {
        StageBExplicitSyncOutcome::SyncFd(master_fd) => {
            if !client_syncs.is_empty() {
                attach_release_sync_fd_to_clients(
                    &mut rt.pending_release_syncs,
                    client_syncs,
                    &master_fd,
                );
            }
            if !implicit_dmabufs.is_empty() {
                attach_release_sync_fd_to_implicit_dmabufs(
                    &rt.loop_handle,
                    &mut rt.pending_release_syncs,
                    implicit_dmabufs,
                    &master_fd,
                );
            }
            resolve_scanout_in_fence(rt, slot, gbm_slot, master_fd)
        }
        StageBExplicitSyncOutcome::AlreadySignaled => {
            signal_all_client_releases(&client_syncs);
            drop_implicit_dmabufs(implicit_dmabufs);
            None
        }
        StageBExplicitSyncOutcome::NotSignaled => {
            wait_wgpu_idle(rt);
            signal_all_client_releases(&client_syncs);
            drop_implicit_dmabufs(implicit_dmabufs);
            None
        }
    }
}

fn drop_implicit_dmabufs(implicit_dmabufs: Vec<ImplicitDmabufSync>) {
    drop(implicit_dmabufs);
}

fn resolve_scanout_in_fence(
    rt: &DrmRuntime,
    slot: &DrmOutputSlot,
    gbm_slot: &Slot<GbmBuffer>,
    master_fd: OwnedFd,
) -> Option<OwnedFd> {
    if slot.supports_in_fence || slot.hdr_needs_modeset_commit {
        return Some(master_fd);
    }
    if !import_scanout_slot_write_fence(gbm_slot, master_fd.as_fd()) {
        wait_wgpu_idle(rt);
    }
    None
}

const MODESET_IN_FENCE_WAIT_MS: u32 = 500;

fn wait_wgpu_idle(rt: &DrmRuntime) {
    let _ = rt.panel_host.context().device().poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: None,
    });
}

fn wait_dmabuf_in_fence_before_modeset(
    rt: &DrmRuntime,
    connector_name: &str,
    in_fence: Option<OwnedFd>,
) {
    let Some(fence_fd) = in_fence else {
        return;
    };
    match crate::syncobj::poll_fd_ready(fence_fd.as_fd(), Some(MODESET_IN_FENCE_WAIT_MS)) {
        Ok(true) => {}
        Ok(false) => {
            warn!(
                connector = %connector_name,
                timeout_ms = MODESET_IN_FENCE_WAIT_MS,
                "timed out waiting for GPU render fence before modeset commit; waiting for wgpu idle"
            );
            wait_wgpu_idle(rt);
        }
        Err(err) => {
            warn!(
                connector = %connector_name,
                error = %err,
                "failed polling GPU render fence before modeset commit; waiting for wgpu idle"
            );
            wait_wgpu_idle(rt);
        }
    }
}

struct DmabufCommitArgs {
    gbm_slot: Arc<Slot<GbmBuffer>>,
    fb_handle: framebuffer::Handle,
    output_u32: (u32, u32),
    in_fence: Option<OwnedFd>,
    damage_plan: Option<OutputFrameDamagePlan>,
    capture_damage_applied: bool,
}

fn map_unified_modeset_error(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    err: UnifiedModesetError,
) -> CompositedFrameError {
    match err {
        UnifiedModesetError::Detached => {
            // Escape hatch left `slot.drm_surface = None`; `render_drm_output_frame` will run
            // full detached-slot teardown without a redundant HDR->SDR revert.
            CompositedFrameError::HdrRevertedToSdr
        }
        UnifiedModesetError::Busy => {
            slot.damage_tracker.invalidate_full();
            CompositedFrameError::Busy
        }
        UnifiedModesetError::Inactive => {
            slot.damage_tracker.invalidate_full();
            CompositedFrameError::Inactive
        }
        UnifiedModesetError::Failed(msg) => {
            slot.damage_tracker.invalidate_full();
            match handle_unified_modeset_failure(rt, slot, Instant::now()) {
                UnifiedModesetFailureAction::Inactive => CompositedFrameError::Inactive,
                UnifiedModesetFailureAction::RetryLater => CompositedFrameError::RetryLater(msg),
                UnifiedModesetFailureAction::RevertHdrToSdr => {
                    CompositedFrameError::HdrRevertedToSdr
                }
            }
        }
    }
}

fn submit_dmabuf_modeset_commit(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    ctx: CompositedRenderContext,
    (args, primary_transform, feedbacks): (
        DmabufCommitArgs,
        smithay::utils::Transform,
        PendingPresentationFeedbacks,
    ),
) -> Result<(), CompositedFrameError> {
    wait_dmabuf_in_fence_before_modeset(rt, &slot.name, args.in_fence);
    let outcome = submit_unified_modeset_commit(
        rt,
        slot,
        UnifiedModesetCommitParams {
            fb: args.fb_handle,
            output_size: args.output_u32,
            primary_transform,
        },
    )
    .map_err(|err| map_unified_modeset_error(rt, slot, err))?;

    record_composited_dmabuf_submitted(
        rt,
        slot,
        ctx,
        SubmittedDmabufFrame {
            gbm_slot: args.gbm_slot,
            feedbacks,
            damage_clips_blob: None,
            damage_plan: args.damage_plan,
            cursor_failed: outcome.cursor_failed,
            capture_damage_applied: args.capture_damage_applied,
        },
    );
    if outcome.rearmed_recovery {
        slot.needs_redraw = true;
        slot.first_frame = true;
    } else {
        slot.hdr_needs_modeset_commit = false;
        if slot.desired_vrr(&rt.state) {
            slot.needs_redraw = true;
        }
    }
    Ok(())
}

fn submit_and_finalize_dmabuf_slot(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    ctx: CompositedRenderContext,
    args: DmabufCommitArgs,
) -> Result<(), CompositedFrameError> {
    let output_transform = OutputTransform::from_quarter_turns(slot.transform);
    let primary_plan = resolve_plane_transform_for_buffer(
        output_transform,
        output_transform,
        &slot.primary_plane_supported_transforms,
    );
    let feedbacks = PendingPresentationFeedbacks::collect_for_output(
        &rt.state,
        slot.output_id,
        slot.mirror_of,
        ctx.pointer_on_this_output,
        false,
        false,
    );

    if slot.hdr_needs_modeset_commit {
        return submit_dmabuf_modeset_commit(
            rt,
            slot,
            ctx,
            (args, primary_plan.kms_transform, feedbacks),
        );
    }

    let Some(gpu) = rt.gpu_active(slot.gpu_node) else {
        return Err(CompositedFrameError::Inactive);
    };
    let damage_clips_blob = build_dmabuf_damage_clips_blob(
        &gpu.drm_fd,
        slot,
        (ctx.desired_vrr, args.output_u32),
        args.damage_plan.as_ref(),
    );
    let cursor_failed = queue_dmabuf_slot_planes(
        &gpu.drm,
        slot,
        rt.session_active,
        DmabufQueueInputs {
            desired_vrr: ctx.desired_vrr,
            output_u32: args.output_u32,
            fb_handle: args.fb_handle,
            primary_transform: primary_plan.kms_transform,
            in_fence: args.in_fence.as_ref(),
            damage_clips_blob: damage_clips_blob.as_ref(),
        },
    )?;

    record_composited_dmabuf_submitted(
        rt,
        slot,
        ctx,
        SubmittedDmabufFrame {
            gbm_slot: args.gbm_slot,
            feedbacks,
            damage_clips_blob,
            damage_plan: args.damage_plan,
            cursor_failed,
            capture_damage_applied: args.capture_damage_applied,
        },
    );
    Ok(())
}

pub(super) struct DmabufQueueInputs<'a> {
    pub(super) desired_vrr: bool,
    pub(super) output_u32: (u32, u32),
    pub(super) fb_handle: framebuffer::Handle,
    pub(super) primary_transform: smithay::utils::Transform,
    pub(super) in_fence: Option<&'a OwnedFd>,
    pub(super) damage_clips_blob: Option<&'a PlaneDamageClips>,
}

pub(super) fn queue_dmabuf_slot_planes(
    drm: &smithay::backend::drm::DrmDevice,
    slot: &mut DrmOutputSlot,
    session_active: bool,
    inputs: DmabufQueueInputs<'_>,
) -> Result<bool, CompositedFrameError> {
    let Some(surface) = slot.drm_surface.as_ref() else {
        return Err(CompositedFrameError::RetryLater(
            "DrmSurface detached before steady-state GBM submit".to_owned(),
        ));
    };
    let spec = CompositedPlanesSpec {
        connector_name: &slot.name,
        desired_vrr: inputs.desired_vrr,
        output_size: inputs.output_u32,
        primary_fb: inputs.fb_handle,
        primary_transform: inputs.primary_transform,
        primary_fence: inputs.in_fence.map(AsFd::as_fd),
        primary_damage_clips: inputs.damage_clips_blob.map(PlaneDamageClips::blob),
        previously_active_overlays: &slot.active_overlay_planes,
        first_frame: slot.first_frame,
    };
    if slot.hdr_enabled {
        return queue_hdr_composited_planes(
            drm,
            slot.crtc,
            surface,
            &mut slot.vrr,
            &mut slot.hw_cursor,
            spec,
        )
        .map_err(|err| map_hdr_plane_commit_error(slot, session_active, err));
    }
    queue_composited_planes(surface, &mut slot.vrr, &mut slot.hw_cursor, spec).map_err(|err| {
        slot.damage_tracker.invalidate_full();
        if is_drm_error_busy(&err) {
            CompositedFrameError::Busy
        } else if is_drm_error_inactive(&err) {
            CompositedFrameError::Inactive
        } else {
            slot.escalate_modeset_after_kms_error(session_active, false, Instant::now());
            CompositedFrameError::RetryLater(format!(
                "DRM commit/page_flip failed for composited GBM frame: {err}"
            ))
        }
    })
}

fn map_hdr_plane_commit_error(
    slot: &mut DrmOutputSlot,
    session_active: bool,
    err: super::hdr::commit::HdrPlaneCommitError,
) -> CompositedFrameError {
    slot.damage_tracker.invalidate_full();
    match err {
        super::hdr::commit::HdrPlaneCommitError::Busy => CompositedFrameError::Busy,
        super::hdr::commit::HdrPlaneCommitError::Inactive => CompositedFrameError::Inactive,
        super::hdr::commit::HdrPlaneCommitError::Failed(msg) => {
            slot.escalate_modeset_after_kms_error(session_active, false, Instant::now());
            CompositedFrameError::RetryLater(format!(
                "DRM HDR commit failed for composited GBM frame: {msg}"
            ))
        }
    }
}

pub(super) fn build_dmabuf_damage_clips_blob(
    drm_fd: &smithay::backend::drm::DrmDeviceFd,
    slot: &DrmOutputSlot,
    params: (bool, (u32, u32)),
    damage_plan: Option<&OutputFrameDamagePlan>,
) -> Option<PlaneDamageClips> {
    let (desired_vrr, output_u32) = params;
    // Attach atomic `FB_DAMAGE_CLIPS` property blob on steady-state partial updates when the
    // primary plane advertises the property; modeset / first-frame / VRR-toggle / full-screen
    // commits pass `None` so Smithay explicitly clears `FB_DAMAGE_CLIPS` to `Blob(0)`.
    let vrr_unchanged = matches!(
        slot.vrr.plan_commit(desired_vrr),
        VrrCommitPlan::Unchanged { .. }
    );
    let steady_state = !slot.first_frame && !slot.has_pending_modeset_commit() && vrr_unchanged;
    let scanout_clips = steady_state
        .then(|| damage_plan.and_then(|plan| plan.scanout_damage_clips.as_deref()))
        .flatten();
    build_primary_plane_damage_clips(
        drm_fd,
        PrimaryDamageClipTarget {
            is_legacy: slot.surface_is_legacy(),
            supports_fb_damage_clips: slot.primary_fb_damage_clips_prop.is_some(),
            output_size: output_u32,
        },
        scanout_clips,
    )
}

pub(super) struct SubmittedDmabufFrame {
    pub(super) gbm_slot: Arc<Slot<GbmBuffer>>,
    pub(super) feedbacks: PendingPresentationFeedbacks,
    pub(super) damage_clips_blob: Option<PlaneDamageClips>,
    pub(super) damage_plan: Option<OutputFrameDamagePlan>,
    pub(super) cursor_failed: bool,
    pub(super) capture_damage_applied: bool,
}

fn apply_composited_frame_capture_damage(
    rt: &mut DrmRuntime,
    output_name: &str,
    output_id: kylver_core::OutputId,
    damage_plan: Option<&OutputFrameDamagePlan>,
) {
    if let Some(plan) = damage_plan {
        rt.state
            .image_capture
            .apply_output_frame_damage(output_name, &plan.current_frame_damage);
        match plan.current_frame_damage {
            crate::backend::damage::FrameDamage::Full => {
                rt.state.capture.mark_recording_output_dirty(output_id);
            }
            crate::backend::damage::FrameDamage::Rects(ref rects) => {
                rt.state
                    .capture
                    .mark_recording_output_damage_rects(output_id, rects);
            }
        }
    } else {
        rt.state.image_capture.mark_output_dirty(output_name);
        rt.state.capture.mark_recording_output_dirty(output_id);
    }
}

pub(super) fn record_composited_dmabuf_submitted(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    ctx: CompositedRenderContext,
    frame: SubmittedDmabufFrame,
) {
    slot.primary_plane_has_damage_clips = frame.damage_clips_blob.is_some();
    if !frame.capture_damage_applied {
        apply_composited_frame_capture_damage(
            rt,
            &slot.name,
            slot.output_id,
            frame.damage_plan.as_ref(),
        );
    }
    if let Some(plan) = frame.damage_plan {
        slot.damage_tracker.commit(plan.pending_commit);
    } else {
        slot.damage_tracker.invalidate_full();
    }
    slot.active_overlay_planes.clear();
    if let Some(swapchain) = slot.gbm_swapchain.as_mut() {
        swapchain.submitted(&frame.gbm_slot);
    }
    let receipts = slot.take_receipts(rt);
    let rendered = std::mem::take(&mut slot.rendered);
    super::runtime::replace_slot_pending_frame(
        slot,
        PresentedFrame::composited(
            PresentedBuffer::CompositedGbmShared {
                _slot: frame.gbm_slot,
            },
            frame.feedbacks,
            rendered,
            receipts,
            frame.damage_clips_blob,
        ),
        &rt.loop_handle,
        &mut rt.pending_release_syncs,
    );
    slot.vblank_pending = true;
    slot.clear_async_flip_state();
    let frame_interval = slot_frame_interval(slot);
    let sched_cfg = rt.effective_frame_scheduling_config();
    slot.scheduler.record_frame_submitted(
        ctx.render_started_at,
        Instant::now(),
        frame_interval,
        sched_cfg,
        slot.vrr.is_active(),
        false,
    );
    slot.busy_retry_at = None;
    slot.first_frame = false;
    slot.locked_frame_pending = rt.state.is_session_lock_secure();
    slot.session_lock_frame_pending = rt.state.core.is_locked();
    slot.needs_redraw = frame.cursor_failed;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;

    #[test]
    fn split_release_submit3_error_never_double_signals_clients() {
        let make_batch = || CompositedSyncBatch {
            explicit: vec![SurfaceSyncPoints::default()],
            implicit: Vec::new(),
        };

        // AlreadySignaled releases once in Submit 1; Submit 3 sees an empty slice.
        let mut already_signals = 0;
        let mut submit3_signals = 0;
        let rem_already = split_post_capture_client_syncs(
            make_batch(),
            StageBExplicitSyncOutcome::AlreadySignaled,
            |_, _| panic!("unexpected SyncFd"),
            |batch| already_signals += batch.explicit.len(),
        );
        submit3_signals += unreleased_client_syncs(rem_already.as_ref()).len();
        assert_eq!(already_signals, 1);
        assert_eq!(submit3_signals, 0);

        // SyncFd attaches once in Submit 1; Submit 3 sees an empty slice.
        let (read_sock, _write_sock) = UnixStream::pair().expect("UnixStream::pair");
        let mut sync_fd_signals = 0;
        let mut submit3_after_fd = 0;
        let rem_fd = split_post_capture_client_syncs(
            make_batch(),
            StageBExplicitSyncOutcome::SyncFd(read_sock.into()),
            |_, batch| sync_fd_signals += batch.explicit.len(),
            |_| panic!("unexpected AlreadySignaled"),
        );
        submit3_after_fd += unreleased_client_syncs(rem_fd.as_ref()).len();
        assert_eq!(sync_fd_signals, 1);
        assert_eq!(submit3_after_fd, 0);

        // NotSignaled defers release to Submit 3 so error path signals exactly once.
        let mut deferred_signals = 0;
        let rem_none = split_post_capture_client_syncs(
            make_batch(),
            StageBExplicitSyncOutcome::NotSignaled,
            |_, _| panic!("unexpected SyncFd"),
            |_| panic!("unexpected AlreadySignaled"),
        );
        deferred_signals += unreleased_client_syncs(rem_none.as_ref()).len();
        assert_eq!(deferred_signals, 1);
    }
}
