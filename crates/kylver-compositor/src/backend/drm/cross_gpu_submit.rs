// SPDX-License-Identifier: MIT

use std::{
    os::fd::{AsFd, OwnedFd},
    time::Instant,
};

use kylver_gpu::{
    AcquireSyncHandle, CopyExecutionRequest, GpuError, ReleaseSyncHandle, StagingAcquireSpec,
    StagingFormatRequest, TransferDmabufDesc, TransferRect, VulkanTransferContext,
    select_staging_fourcc, wait_sync_fd_blocking,
};
use smithay::{
    backend::allocator::{Buffer, Slot, dmabuf::AsDmabuf, gbm::GbmBuffer},
    backend::drm::DrmNode,
    reexports::drm::control::framebuffer,
};
use tracing::warn;

use super::{
    buffers::import_dmabuf_into_scanout_swapchain,
    cross_gpu::{
        CrossGpuWaitTarget, DisplayFencePollAction, classify_display_poll_outcome,
        recover_secondary_gpu_device_lost, select_cross_gpu_wait_target,
    },
    explicit_sync::{
        attach_release_sync_fd_to_clients, collect_composited_explicit_sync_points_for_output,
        prepare_composited_acquire_waits, signal_all_client_releases,
    },
    gpu_state::DrmGpuSlot,
    hdr::commit::{
        UnifiedModesetCommitParams, UnifiedModesetError, UnifiedModesetFailureAction,
        handle_unified_modeset_failure, submit_unified_modeset_commit,
    },
    render::CompositedRenderContext,
    render_composited::{
        DmabufQueueInputs, SubmittedDmabufFrame, acquire_gbm_slot_and_fb,
        build_dmabuf_damage_clips_blob, build_slot_render_target_spec_with_swap_rb,
        queue_dmabuf_slot_planes, record_composited_dmabuf_submitted, slot_include_software_cursor,
    },
    runtime::{CompositedFrameError, DrmOutputSlot, DrmRuntime},
    transforms::resolve_plane_transform_for_buffer,
};
use crate::{
    backend::{
        damage::OutputFrameDamagePlan,
        scene::{
            FrameRenderTarget, StageBDamageHook, StageBExplicitSyncBatch,
            StageBExplicitSyncOutcome, StageBRenderOptions, StageBScanoutSubmission,
        },
    },
    presentation::PendingPresentationFeedbacks,
    syncobj::SurfaceSyncPoints,
};

const DISPLAY_FENCE_WAIT_TIMEOUT_MS: u32 = 500;

fn wait_display_sync_fd(connector_name: &str, fd: OwnedFd) {
    let poll_res = wait_sync_fd_blocking(fd.as_fd(), Some(DISPLAY_FENCE_WAIT_TIMEOUT_MS));
    if matches!(poll_res, Ok(false)) {
        warn!(
            connector = %connector_name,
            timeout_ms = DISPLAY_FENCE_WAIT_TIMEOUT_MS,
            "timed out waiting on display GPU d_done_sync_fd; continuing without stalling render GPU"
        );
    } else if let Err(ref err) = poll_res {
        warn!(
            connector = %connector_name,
            error = %err,
            "error polling display GPU d_done_sync_fd"
        );
    }
    if classify_display_poll_outcome(poll_res.map_err(|_| ()))
        == DisplayFencePollAction::WaitDisplayFence
    {
        let _ = wait_sync_fd_blocking(fd.as_fd(), Some(DISPLAY_FENCE_WAIT_TIMEOUT_MS));
    }
}

pub(super) fn render_zero_copy_cross_gpu_frame(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    ctx: CompositedRenderContext,
) -> Result<(), CompositedFrameError> {
    let (gbm_slot, fb_handle, slot_key) = acquire_gbm_slot_and_fb(rt, slot)?;
    let output_u32 = slot.physical_size_u32();
    import_zero_copy_slot(rt, slot, &gbm_slot, slot_key)?;

    let scene_output_id = slot.mirror_of.unwrap_or(slot.output_id);
    let client_syncs = collect_composited_explicit_sync_points_for_output(
        &rt.state,
        scene_output_id,
        ctx.pointer_on_this_output,
    );
    let (acquire_waits, release_signal) = prepare_sync_handles(rt, &client_syncs)?;
    let (sync_outcome, damage_plan) = run_zero_copy_scene_pass(
        rt,
        slot,
        ctx,
        ZeroCopyPassArgs {
            slot_key,
            output_u32,
            client_syncs: &client_syncs,
            acquire_waits,
            release_signal,
        },
    )?;
    let r_done_fd = extract_r_done_fd(rt, sync_outcome, client_syncs);
    submit_cross_gpu_display_flip(
        rt,
        slot,
        ctx,
        CrossGpuFlipArgs {
            gbm_slot,
            fb_handle,
            output_u32,
            d_done_sync_fd: r_done_fd,
            damage_plan,
        },
    )
}

fn import_zero_copy_slot(
    rt: &DrmRuntime,
    slot: &mut DrmOutputSlot,
    gbm_slot: &Slot<GbmBuffer>,
    slot_key: u64,
) -> Result<(), CompositedFrameError> {
    let dmabuf = gbm_slot.export().map_err(|err| {
        CompositedFrameError::FallbackToCpu(format!("zero-copy GBM export failed: {err}"))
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
        other => CompositedFrameError::FallbackToCpu(format!(
            "zero-copy ScanoutSwapchain import failed: {other}"
        )),
    })
}

struct ZeroCopyPassArgs<'a> {
    slot_key: u64,
    output_u32: (u32, u32),
    client_syncs: &'a [SurfaceSyncPoints],
    acquire_waits: Vec<AcquireSyncHandle>,
    release_signal: Option<ReleaseSyncHandle>,
}

struct PassTarget<'a> {
    view: &'a wgpu::TextureView,
    texture: &'a wgpu::Texture,
    format: wgpu::TextureFormat,
    include_cursor: bool,
    scanout_slot: Option<&'a kylver_gpu::ScanoutSlot>,
    slot_key: u64,
    target_source_key: Option<(u64, u64)>,
}

struct PassRequest<'a> {
    client_syncs: &'a [SurfaceSyncPoints],
    waits: Vec<AcquireSyncHandle>,
    signal: Option<ReleaseSyncHandle>,
    label: &'static str,
}

struct SlotRenderState<'a> {
    backdrop_blur: &'a mut kylver_gpu::BackdropBlurPipeline,
    rendered: &'a mut crate::presentation::FrameContents,
    damage_tracker: &'a mut crate::backend::damage::OutputDamageTracker,
}

fn execute_target_scene_pass(
    rt: &mut DrmRuntime,
    target_spec: crate::backend::scene::OutputRenderTargetSpec,
    slot_state: SlotRenderState<'_>,
    (target, req): (PassTarget<'_>, PassRequest<'_>),
) -> Result<(StageBExplicitSyncOutcome, Option<OutputFrameDamagePlan>), CompositedFrameError> {
    let mut sync_outcome = StageBExplicitSyncOutcome::NotSignaled;
    let mut damage_plan = None;

    std::mem::swap(&mut rt.scene.backdrop_blur, slot_state.backdrop_blur);
    let frame_req = FrameRenderTarget::new(target.view, Some(target.texture), target.format)
        .output(
            target_spec,
            StageBRenderOptions {
                include_cursor: target.include_cursor,
                exclude_capture_ui: false,
                only_window: None,
                target_source_key: target.target_source_key,
            },
        )
        .with_scanout(StageBScanoutSubmission {
            contents: Some(slot_state.rendered),
            acquire_slot: target.scanout_slot,
            release_slot: target.scanout_slot,
            explicit_sync: Some(StageBExplicitSyncBatch {
                pool: &mut rt.explicit_sync,
                waits: req.waits,
                signal: req.signal,
                outcome: &mut sync_outcome,
            }),
            damage: Some(StageBDamageHook {
                tracker: slot_state.damage_tracker,
                slot_key: target.slot_key,
                plan_out: &mut damage_plan,
            }),
        });
    let res = rt
        .scene
        .render_frame(&mut rt.state, &mut rt.panel_host, frame_req);
    std::mem::swap(&mut rt.scene.backdrop_blur, slot_state.backdrop_blur);
    rt.wgpu_maintenance.mark_dirty();
    if let Err(err) = res {
        slot_state.damage_tracker.invalidate_full();
        signal_all_client_releases(req.client_syncs);
        return Err(match err {
            GpuError::DeviceLost => CompositedFrameError::DeviceLost,
            other => CompositedFrameError::RetryLater(format!("{} failed: {other}", req.label)),
        });
    }
    Ok((sync_outcome, damage_plan))
}

fn run_zero_copy_scene_pass(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    ctx: CompositedRenderContext,
    args: ZeroCopyPassArgs<'_>,
) -> Result<(StageBExplicitSyncOutcome, Option<OutputFrameDamagePlan>), CompositedFrameError> {
    let include_cursor = slot_include_software_cursor(slot, ctx.pointer_on_this_output);
    let scanout_slot = slot
        .scanout_swapchain
        .get_slot(args.slot_key)
        .ok_or_else(|| {
            CompositedFrameError::FallbackToCpu("zero-copy slot missing after import".to_owned())
        })?;
    let swaps_rb = scanout_slot.swaps_red_blue();
    let target_spec = build_slot_render_target_spec_with_swap_rb(
        slot,
        ctx.logical_rect,
        args.output_u32,
        swaps_rb,
    );
    let scanout_slot = slot
        .scanout_swapchain
        .get_slot(args.slot_key)
        .ok_or_else(|| {
            CompositedFrameError::FallbackToCpu("zero-copy slot missing after import".to_owned())
        })?;
    let target = PassTarget {
        view: scanout_slot.view(),
        texture: scanout_slot.texture(),
        format: scanout_slot.format(),
        include_cursor,
        scanout_slot: Some(scanout_slot),
        slot_key: args.slot_key,
        target_source_key: Some((args.slot_key, scanout_slot.generation())),
    };
    let req = PassRequest {
        client_syncs: args.client_syncs,
        waits: args.acquire_waits,
        signal: args.release_signal,
        label: "zero-copy render",
    };
    let slot_state = SlotRenderState {
        backdrop_blur: &mut slot.backdrop_blur,
        rendered: &mut slot.rendered,
        damage_tracker: &mut slot.damage_tracker,
    };
    execute_target_scene_pass(rt, target_spec, slot_state, (target, req))
}

pub(super) fn render_gpu_blit_cross_gpu_frame(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    ctx: CompositedRenderContext,
) -> Result<(), CompositedFrameError> {
    let gpu_node = slot.gpu_node;
    let (gbm_slot, fb_handle, slot_key) = acquire_gbm_slot_and_fb(rt, slot)?;
    let output_u32 = slot.physical_size_u32();
    let render_fourcc = choose_staging_format(rt, slot, gpu_node)?;
    let lease = acquire_staging_lease(rt, slot, gpu_node, (output_u32, render_fourcc))?;

    let scene_output_id = slot.mirror_of.unwrap_or(slot.output_id);
    let client_syncs = collect_composited_explicit_sync_points_for_output(
        &rt.state,
        scene_output_id,
        ctx.pointer_on_this_output,
    );
    let (mut acquire_waits, release_signal) = prepare_sync_handles(rt, &client_syncs)?;
    if let Some(d_fd) = lease.wait_d_done_fd
        && let Ok(wait_handle) = rt.explicit_sync.import_acquire_sync_fd(d_fd)
    {
        acquire_waits.push(wait_handle);
    }

    let rendered = render_scene_into_staging_slot(
        rt,
        slot,
        ctx,
        StagingRenderArgs {
            staging_idx: lease.slot_index,
            output_u32,
            client_syncs,
            acquire_waits,
            release_signal,
        },
    )?;
    let (d_done_fd, guard_fd) = execute_display_copy(
        rt,
        slot,
        DisplayCopyArgs {
            gpu_node,
            staging_idx: lease.slot_index,
            gbm_slot: &gbm_slot,
            slot_key,
            output_u32,
            frame_damage: &rendered.frame_damage,
            r_done_fd: rendered.r_done_fd,
        },
    )?;
    slot.cross_gpu
        .staging_ring
        .store_d_done_sync_fd(lease.slot_index, guard_fd);
    slot.cross_gpu
        .damage_age
        .record_write(slot_key, &rendered.frame_damage);

    submit_cross_gpu_display_flip(
        rt,
        slot,
        ctx,
        CrossGpuFlipArgs {
            gbm_slot,
            fb_handle,
            output_u32,
            d_done_sync_fd: d_done_fd,
            damage_plan: rendered.damage_plan,
        },
    )
}

fn choose_staging_format(
    rt: &DrmRuntime,
    slot: &mut DrmOutputSlot,
    gpu_node: DrmNode,
) -> Result<u32, CompositedFrameError> {
    let display_fourcc = slot.scanout_config.fourcc as u32;
    let supports_graphics = rt
        .gpu_active(gpu_node)
        .and_then(|g| g.transfer_ctx.as_ref())
        .is_some_and(VulkanTransferContext::supports_graphics_blit);
    let render_ctx = rt.panel_host.context();
    let render_fourccs = [
        display_fourcc,
        kylver_gpu::DRM_FORMAT_XRGB8888,
        kylver_gpu::DRM_FORMAT_XBGR2101010,
    ];
    let choice = select_staging_fourcc(
        StagingFormatRequest {
            render_fourccs: &render_fourccs,
            display_fourccs: &[display_fourcc],
            hdr_enabled: slot.hdr_enabled,
            supports_graphics_blit: supports_graphics,
        },
        |f| {
            render_ctx
                .query_transfer_features(f, kylver_gpu::DRM_FORMAT_MOD_LINEAR)
                .transfer_src
        },
    )
    .ok_or_else(|| {
        CompositedFrameError::FallbackToCpu(
            "no compatible transfer format between render and display GPUs".to_owned(),
        )
    })?;
    slot.cross_gpu.last_copy_mode = Some(choice.copy_mode);
    Ok(choice.render_fourcc)
}

fn acquire_staging_lease(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    gpu_node: DrmNode,
    shape: ((u32, u32), u32),
) -> Result<kylver_gpu::StagingSlotLease, CompositedFrameError> {
    let ((width, height), fourcc) = shape;
    let d_device_lost = rt
        .gpu_active(gpu_node)
        .and_then(|g| g.transfer_ctx.as_ref())
        .is_some_and(VulkanTransferContext::is_device_lost);
    let fallback = rt
        .gpus
        .get_mut(&gpu_node)
        .and_then(DrmGpuSlot::active_mut)
        .and_then(|g| g.transfer_ctx.as_mut());
    slot.cross_gpu
        .staging_ring
        .acquire_slot(
            rt.panel_host.context(),
            StagingAcquireSpec {
                width,
                height,
                fourcc,
                d_device_lost,
            },
            fallback,
        )
        .map_err(|err| match err {
            GpuError::DeviceLost => CompositedFrameError::DeviceLost,
            other => {
                CompositedFrameError::FallbackToCpu(format!("staging ring acquire failed: {other}"))
            }
        })
}

fn damage_rects_from_plan(plan: Option<&OutputFrameDamagePlan>) -> Vec<TransferRect> {
    let Some(clips) = plan.and_then(|p| p.scanout_damage_clips.as_deref()) else {
        return Vec::new();
    };
    clips
        .iter()
        .filter_map(|r| {
            (r.width > 0 && r.height > 0).then_some(TransferRect {
                x: r.x,
                y: r.y,
                width: r.width,
                height: r.height,
            })
        })
        .collect()
}

struct StagingRenderArgs {
    staging_idx: usize,
    output_u32: (u32, u32),
    client_syncs: Vec<SurfaceSyncPoints>,
    acquire_waits: Vec<AcquireSyncHandle>,
    release_signal: Option<ReleaseSyncHandle>,
}

struct StagingRenderOutput {
    r_done_fd: Option<OwnedFd>,
    damage_plan: Option<OutputFrameDamagePlan>,
    frame_damage: Vec<TransferRect>,
}

fn render_scene_into_staging_slot(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    ctx: CompositedRenderContext,
    mut args: StagingRenderArgs,
) -> Result<StagingRenderOutput, CompositedFrameError> {
    let acq_cmd = slot
        .cross_gpu
        .staging_ring
        .slot(args.staging_idx)
        .ok_or_else(|| {
            CompositedFrameError::FallbackToCpu("staging slot missing after acquire".to_owned())
        })?
        .encode_acquire_on_render(rt.panel_host.context());
    if let Some(cmd) = acq_cmd {
        let _ = rt.panel_host.context().queue().submit([cmd]);
    }
    let (sync_outcome, damage_plan) = run_staging_scene_pass(rt, slot, ctx, &mut args)?;
    let rel_cmd = slot
        .cross_gpu
        .staging_ring
        .slot(args.staging_idx)
        .and_then(|s| s.encode_release_on_render(rt.panel_host.context()));
    let r_done_outcome = submit_staging_release_barrier(
        rt,
        rel_cmd,
        (args.release_signal, sync_outcome),
        &args.client_syncs,
    )?;
    if let Some(s) = slot.cross_gpu.staging_ring.slot_mut(args.staging_idx) {
        s.mark_contents_defined();
    }
    let frame_damage = damage_rects_from_plan(damage_plan.as_ref());
    Ok(StagingRenderOutput {
        r_done_fd: extract_r_done_fd(rt, r_done_outcome, args.client_syncs),
        damage_plan,
        frame_damage,
    })
}

fn run_staging_scene_pass(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    ctx: CompositedRenderContext,
    args: &mut StagingRenderArgs,
) -> Result<(StageBExplicitSyncOutcome, Option<OutputFrameDamagePlan>), CompositedFrameError> {
    let include_cursor = slot_include_software_cursor(slot, ctx.pointer_on_this_output);
    let staging_swaps_rb = slot
        .cross_gpu
        .staging_ring
        .slot(args.staging_idx)
        .ok_or_else(|| {
            CompositedFrameError::FallbackToCpu("staging slot missing during render".to_owned())
        })?
        .format_info()
        .swaps_red_blue();
    let target_spec = build_slot_render_target_spec_with_swap_rb(
        slot,
        ctx.logical_rect,
        args.output_u32,
        staging_swaps_rb,
    );
    let staging_slot = slot
        .cross_gpu
        .staging_ring
        .slot(args.staging_idx)
        .ok_or_else(|| {
            CompositedFrameError::FallbackToCpu("staging slot missing during render".to_owned())
        })?;
    let target = PassTarget {
        view: staging_slot.view(),
        texture: staging_slot.texture(),
        format: staging_slot.format_info().wgpu_format,
        include_cursor,
        scanout_slot: None,
        slot_key: staging_slot.staging_key(),
        target_source_key: None,
    };
    let req = PassRequest {
        client_syncs: &args.client_syncs,
        waits: std::mem::take(&mut args.acquire_waits),
        signal: None,
        label: "staging scene render",
    };
    let slot_state = SlotRenderState {
        backdrop_blur: &mut slot.backdrop_blur,
        rendered: &mut slot.rendered,
        damage_tracker: &mut slot.damage_tracker,
    };
    execute_target_scene_pass(rt, target_spec, slot_state, (target, req))
}

fn submit_staging_release_barrier(
    rt: &mut DrmRuntime,
    rel_cmd: Option<wgpu::CommandBuffer>,
    signal_and_fallback: (Option<ReleaseSyncHandle>, StageBExplicitSyncOutcome),
    client_syncs: &[SurfaceSyncPoints],
) -> Result<StageBExplicitSyncOutcome, CompositedFrameError> {
    let (release_signal, fallback_outcome) = signal_and_fallback;
    let (cmd, sig) = match (rel_cmd, release_signal) {
        (Some(cmd), Some(sig)) => (cmd, sig),
        (_, maybe_sig) => {
            if let Some(sig) = maybe_sig {
                rt.explicit_sync.cancel_release(sig);
            }
            return Ok(fallback_outcome);
        }
    };
    match rt.explicit_sync.submit_wgpu_with_sync(
        rt.panel_host.context(),
        [cmd],
        Vec::new(),
        Some(sig),
    ) {
        Ok(r) => Ok(r
            .release_sync_fd
            .map_or(fallback_outcome, StageBExplicitSyncOutcome::SyncFd)),
        Err(GpuError::DeviceLost) => {
            signal_all_client_releases(client_syncs);
            Err(CompositedFrameError::DeviceLost)
        }
        Err(err) => {
            signal_all_client_releases(client_syncs);
            Err(CompositedFrameError::RetryLater(format!(
                "staging release barrier submit failed: {err}"
            )))
        }
    }
}

struct DisplayCopyArgs<'a> {
    gpu_node: DrmNode,
    staging_idx: usize,
    gbm_slot: &'a Slot<GbmBuffer>,
    slot_key: u64,
    output_u32: (u32, u32),
    frame_damage: &'a [TransferRect],
    r_done_fd: Option<OwnedFd>,
}

fn execute_display_copy(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    args: DisplayCopyArgs<'_>,
) -> Result<(Option<OwnedFd>, Option<OwnedFd>), CompositedFrameError> {
    let scanout_dmabuf = args.gbm_slot.export().map_err(|err| {
        CompositedFrameError::FallbackToCpu(format!("display GBM export failed: {err}"))
    })?;
    let scanout_planes: Vec<_> = scanout_dmabuf
        .handles()
        .zip(scanout_dmabuf.offsets())
        .zip(scanout_dmabuf.strides())
        .take(kylver_gpu::MAX_DMABUF_PLANES)
        .map(|((fd, offset), stride)| kylver_gpu::DmabufPlaneDesc { fd, offset, stride })
        .collect();
    let scanout_fmt = scanout_dmabuf.format();
    let scanout_desc = TransferDmabufDesc {
        width: args.output_u32.0,
        height: args.output_u32.1,
        fourcc: scanout_fmt.code as u32,
        modifier: u64::from(scanout_fmt.modifier),
        planes: &scanout_planes,
    };

    let staging_slot = slot
        .cross_gpu
        .staging_ring
        .slot(args.staging_idx)
        .ok_or_else(|| {
            CompositedFrameError::FallbackToCpu("staging slot missing before copy".to_owned())
        })?;
    let staging_key = staging_slot.staging_key();
    let dst_initialized = rt
        .gpu_active(args.gpu_node)
        .and_then(|g| g.transfer_ctx.as_ref())
        .is_some_and(|tctx| tctx.is_scanout_initialized(args.slot_key));
    let (_full, rects) = slot.cross_gpu.damage_age.plan_copy_rects(
        (args.slot_key, dst_initialized),
        args.frame_damage,
        args.output_u32,
    );
    let copy_res = staging_slot.with_dmabuf_desc(|staging_desc| {
        let Some(tctx) = rt
            .gpus
            .get_mut(&args.gpu_node)
            .and_then(DrmGpuSlot::active_mut)
            .and_then(|g| g.transfer_ctx.as_mut())
        else {
            return Err(GpuError::ScanoutTarget(
                "secondary VulkanTransferContext missing".to_owned(),
            ));
        };
        tctx.execute_copy(CopyExecutionRequest {
            staging_key,
            staging_desc,
            scanout_slot_key: args.slot_key,
            scanout_desc: &scanout_desc,
            damage_rects: &rects,
            r_done_sync_fd: args.r_done_fd,
        })
    });
    handle_display_copy_result(rt, slot, (args.gpu_node, args.slot_key), copy_res)
}

fn handle_display_copy_result(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    target: (DrmNode, u64),
    copy_res: Result<(Option<OwnedFd>, Option<OwnedFd>), GpuError>,
) -> Result<(Option<OwnedFd>, Option<OwnedFd>), CompositedFrameError> {
    let (gpu_node, slot_key) = target;
    match copy_res {
        Ok(fds) => Ok(fds),
        Err(GpuError::DeviceLost) => {
            recover_secondary_gpu_device_lost(rt, gpu_node);
            Err(CompositedFrameError::RetryLater(
                "secondary VulkanTransferContext recovered after DEVICE_LOST".to_owned(),
            ))
        }
        Err(err) => {
            slot.cross_gpu.damage_age.invalidate_slot(slot_key);
            Err(CompositedFrameError::FallbackToCpu(format!(
                "cross-GPU copy failed: {err}"
            )))
        }
    }
}

fn prepare_sync_handles(
    rt: &mut DrmRuntime,
    client_syncs: &[SurfaceSyncPoints],
) -> Result<(Vec<AcquireSyncHandle>, Option<ReleaseSyncHandle>), CompositedFrameError> {
    let acquire_waits = match prepare_composited_acquire_waits(&mut rt.explicit_sync, client_syncs)
    {
        Ok(waits) => waits,
        Err(GpuError::DeviceLost) => {
            signal_all_client_releases(client_syncs);
            return Err(CompositedFrameError::DeviceLost);
        }
        Err(_) => Vec::new(),
    };
    if !rt.explicit_sync.is_explicit() {
        return Ok((acquire_waits, None));
    }
    match rt.explicit_sync.prepare_release_sync() {
        Ok(h) => Ok((acquire_waits, Some(h))),
        Err(GpuError::DeviceLost) => {
            for w in acquire_waits {
                rt.explicit_sync.cancel_acquire(w);
            }
            signal_all_client_releases(client_syncs);
            Err(CompositedFrameError::DeviceLost)
        }
        Err(_) => Ok((acquire_waits, None)),
    }
}

fn extract_r_done_fd(
    rt: &mut DrmRuntime,
    sync_outcome: StageBExplicitSyncOutcome,
    client_syncs: Vec<SurfaceSyncPoints>,
) -> Option<OwnedFd> {
    match sync_outcome {
        StageBExplicitSyncOutcome::SyncFd(master_fd) => {
            attach_release_sync_fd_to_clients(
                &mut rt.pending_release_syncs,
                client_syncs,
                &master_fd,
            );
            Some(master_fd)
        }
        StageBExplicitSyncOutcome::AlreadySignaled | StageBExplicitSyncOutcome::NotSignaled => {
            signal_all_client_releases(&client_syncs);
            None
        }
    }
}

struct CrossGpuFlipArgs {
    gbm_slot: Slot<GbmBuffer>,
    fb_handle: framebuffer::Handle,
    output_u32: (u32, u32),
    d_done_sync_fd: Option<OwnedFd>,
    damage_plan: Option<OutputFrameDamagePlan>,
}

fn submit_cross_gpu_display_flip(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    ctx: CompositedRenderContext,
    mut args: CrossGpuFlipArgs,
) -> Result<(), CompositedFrameError> {
    let output_transform = kylver_gpu::OutputTransform::from_quarter_turns(slot.transform);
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
    let in_fence = resolve_display_in_fence(slot, args.d_done_sync_fd.take());
    if slot.hdr_needs_modeset_commit {
        return submit_cross_gpu_modeset_flip(
            rt,
            slot,
            (ctx, primary_plan.kms_transform, feedbacks),
            args,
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
            in_fence: in_fence.as_ref(),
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
        },
    );
    Ok(())
}

fn resolve_display_in_fence(
    slot: &DrmOutputSlot,
    d_done_sync_fd: Option<OwnedFd>,
) -> Option<OwnedFd> {
    match select_cross_gpu_wait_target(
        slot.supports_in_fence,
        slot.hdr_needs_modeset_commit,
        false,
        d_done_sync_fd,
    ) {
        CrossGpuWaitTarget::AttachInFence(fd) => Some(fd),
        CrossGpuWaitTarget::WaitDisplayFence(fd) => {
            wait_display_sync_fd(&slot.name, fd);
            None
        }
        CrossGpuWaitTarget::None => None,
    }
}

fn submit_cross_gpu_modeset_flip(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    meta: (
        CompositedRenderContext,
        smithay::utils::Transform,
        PendingPresentationFeedbacks,
    ),
    args: CrossGpuFlipArgs,
) -> Result<(), CompositedFrameError> {
    let (ctx, primary_transform, feedbacks) = meta;
    let outcome = submit_unified_modeset_commit(
        rt,
        slot,
        UnifiedModesetCommitParams {
            fb: args.fb_handle,
            output_size: args.output_u32,
            primary_transform,
        },
    )
    .map_err(|err| map_modeset_error(rt, slot, err))?;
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
        },
    );
    slot.hdr_needs_modeset_commit = outcome.rearmed_recovery;
    Ok(())
}

fn map_modeset_error(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    err: UnifiedModesetError,
) -> CompositedFrameError {
    match err {
        UnifiedModesetError::Detached => CompositedFrameError::HdrRevertedToSdr,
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
