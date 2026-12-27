// SPDX-License-Identifier: MIT

use std::{
    os::fd::{AsFd, OwnedFd},
    sync::Arc,
};

use kylver_gpu::{AcquireSyncHandle, GpuError, ReleaseSyncHandle, ZeroCopyVariant};
use smithay::{
    backend::{
        allocator::{Slot, dmabuf::AsDmabuf, gbm::GbmBuffer},
        drm::gbm::{GbmFramebuffer, framebuffer_from_dmabuf},
    },
    reexports::rustix::io::fcntl_dupfd_cloexec,
};

use super::{
    buffers::import_dmabuf_into_scanout_swapchain,
    cross_gpu_submit::{
        CrossGpuFlipArgs, CrossGpuFlipBuffer, PassRequest, PassTarget, SlotRenderState,
        StagingRenderArgs, acquire_staging_lease_avoiding, execute_target_scene_pass,
        extract_r_done_fd, prepare_sync_handles, render_scene_into_staging_slot,
        submit_cross_gpu_display_flip,
    },
    explicit_sync::{
        collect_composited_explicit_sync_points_for_output, signal_all_client_releases,
    },
    formats::smithay_dmabuf_from_exported,
    render::CompositedRenderContext,
    render_composited::{
        acquire_gbm_slot_and_fb, build_slot_render_target_spec_with_swap_rb,
        slot_include_software_cursor,
    },
    runtime::{CompositedFrameError, DrmOutputSlot, DrmRuntime, PresentedFrame},
};
use crate::{
    backend::{damage::OutputFrameDamagePlan, scene::StageBExplicitSyncOutcome},
    syncobj::SurfaceSyncPoints,
};

pub(super) fn render_zero_copy_cross_gpu_frame(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    variant: ZeroCopyVariant,
    ctx: CompositedRenderContext,
) -> Result<(), CompositedFrameError> {
    match variant {
        ZeroCopyVariant::DisplayAllocated => {
            render_zero_copy_display_allocated_frame(rt, slot, ctx)
        }
        ZeroCopyVariant::RenderAllocated => render_zero_copy_render_allocated_frame(rt, slot, ctx),
    }
}

fn prepare_zero_copy_sync_handles(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    client_syncs: &[SurfaceSyncPoints],
) -> Result<(Vec<AcquireSyncHandle>, Option<ReleaseSyncHandle>), CompositedFrameError> {
    let (mut acquire_waits, release_signal) = match prepare_sync_handles(rt, client_syncs) {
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

fn render_zero_copy_display_allocated_frame(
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
    let (acquire_waits, release_signal) = prepare_zero_copy_sync_handles(rt, slot, &client_syncs)?;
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
    super::foreign_surface_sync::flush_pending_foreign_r_done(rt, slot, r_done_fd.as_ref());
    submit_cross_gpu_display_flip(
        rt,
        slot,
        ctx,
        CrossGpuFlipArgs {
            buffer: CrossGpuFlipBuffer::Gbm(gbm_slot),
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

fn run_zero_copy_scene_pass(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    ctx: CompositedRenderContext,
    args: ZeroCopyPassArgs<'_>,
) -> Result<(StageBExplicitSyncOutcome, Option<OutputFrameDamagePlan>), CompositedFrameError> {
    let include_cursor = slot_include_software_cursor(slot, ctx.pointer_on_this_output);
    let Some(scanout_slot) = slot.scanout_swapchain.get_slot(args.slot_key) else {
        for w in args.acquire_waits {
            rt.explicit_sync.cancel_acquire(w);
        }
        if let Some(sig) = args.release_signal {
            rt.explicit_sync.cancel_release(sig);
        }
        signal_all_client_releases(args.client_syncs);
        return Err(CompositedFrameError::FallbackToCpu(
            "zero-copy slot missing after import".to_owned(),
        ));
    };
    let target_spec = build_slot_render_target_spec_with_swap_rb(
        slot,
        ctx.logical_rect,
        args.output_u32,
        scanout_slot.swaps_red_blue(),
    );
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

fn render_zero_copy_render_allocated_frame(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    ctx: CompositedRenderContext,
) -> Result<(), CompositedFrameError> {
    let gpu_node = slot.gpu_node;
    let output_u32 = slot.physical_size_u32();
    let render_fourcc = choose_render_zero_copy_format(rt, slot)?;
    let busy_keys = (
        slot.pending_frame
            .as_ref()
            .and_then(PresentedFrame::staging_key),
        slot.current_frame
            .as_ref()
            .and_then(PresentedFrame::staging_key),
    );
    let lease = acquire_staging_lease_avoiding(
        rt,
        slot,
        gpu_node,
        ((output_u32, render_fourcc), busy_keys),
    )?;
    let scene_output_id = slot.mirror_of.unwrap_or(slot.output_id);
    let client_syncs = collect_composited_explicit_sync_points_for_output(
        &rt.state,
        scene_output_id,
        ctx.pointer_on_this_output,
    );
    let (acquire_waits, release_signal) = prepare_zero_copy_sync_handles(rt, slot, &client_syncs)?;
    let mut rendered = render_scene_into_staging_slot(
        rt,
        slot,
        ctx,
        StagingRenderArgs {
            staging_idx: lease.slot_index,
            output_u32,
            client_syncs,
            acquire_waits,
            release_signal,
            wait_d_done_fd: lease.wait_d_done_fd,
        },
    )?;
    super::foreign_surface_sync::flush_pending_foreign_r_done(
        rt,
        slot,
        rendered.r_done_fd.as_ref(),
    );
    let (staging_key, fb) =
        attach_render_zero_copy_fb(rt, slot, lease.slot_index, rendered.r_done_fd.as_ref())
            .inspect_err(|_| {
                slot.cross_gpu
                    .staging_ring
                    .store_d_done_sync_fd(lease.slot_index, rendered.r_done_fd.take());
            })?;
    let fb_handle = *(*fb).as_ref();
    submit_cross_gpu_display_flip(
        rt,
        slot,
        ctx,
        CrossGpuFlipArgs {
            buffer: CrossGpuFlipBuffer::RenderZeroCopy { staging_key, fb },
            fb_handle,
            output_u32,
            d_done_sync_fd: rendered.r_done_fd,
            damage_plan: rendered.damage_plan,
        },
    )
}

fn attach_render_zero_copy_fb(
    rt: &DrmRuntime,
    slot: &mut DrmOutputSlot,
    slot_index: usize,
    r_done_fd: Option<&OwnedFd>,
) -> Result<(u64, Arc<GbmFramebuffer>), CompositedFrameError> {
    let fb_entry = ensure_render_staging_fb(rt, slot, slot_index)?;
    let guard_fd = dup_optional_fd(r_done_fd).map_err(|err| {
        CompositedFrameError::FallbackToCpu(format!("dup r_done_fd failed: {err}"))
    })?;
    slot.cross_gpu
        .staging_ring
        .store_d_done_sync_fd(slot_index, guard_fd);
    Ok(fb_entry)
}

fn choose_render_zero_copy_format(
    rt: &DrmRuntime,
    slot: &DrmOutputSlot,
) -> Result<u32, CompositedFrameError> {
    let desired = slot.scanout_config.fourcc as u32;
    let render_ctx = rt.panel_host.context();
    let linear_ok = |f: u32| {
        render_ctx
            .query_transfer_features(f, kylver_gpu::DRM_FORMAT_MOD_LINEAR)
            .transfer_src
    };
    if linear_ok(desired) {
        return Ok(desired);
    }
    if linear_ok(kylver_gpu::DRM_FORMAT_XRGB8888) {
        return Ok(kylver_gpu::DRM_FORMAT_XRGB8888);
    }
    Err(CompositedFrameError::FallbackToCpu(
        "no render-allocated zero-copy linear format available".to_owned(),
    ))
}

fn ensure_render_staging_fb(
    rt: &DrmRuntime,
    slot: &mut DrmOutputSlot,
    staging_idx: usize,
) -> Result<(u64, Arc<GbmFramebuffer>), CompositedFrameError> {
    slot.cross_gpu.prune_render_fb_cache();
    let staging_slot = slot
        .cross_gpu
        .staging_ring
        .slot(staging_idx)
        .ok_or_else(|| {
            CompositedFrameError::FallbackToCpu("staging slot missing before addfb2".to_owned())
        })?;
    let staging_key = staging_slot.staging_key();
    if let Some(fb) = slot.cross_gpu.render_fb_cache.get(&staging_key) {
        return Ok((staging_key, Arc::clone(fb)));
    }
    let Some(gpu) = rt.gpu_active(slot.gpu_node) else {
        return Err(CompositedFrameError::Inactive);
    };
    let Some(gbm) = gpu.gbm.as_ref() else {
        return Err(CompositedFrameError::FallbackToCpu(
            "secondary GPU has no GBM device for render-allocated zero-copy".to_owned(),
        ));
    };
    // Stamp R's render node onto the R-allocated DMA-BUF.
    let dmabuf = smithay_dmabuf_from_exported(staging_slot.exported_dmabuf(), rt.render_node)
        .ok_or_else(|| {
            CompositedFrameError::FallbackToCpu(
                "failed to build Smithay Dmabuf from render staging slot".to_owned(),
            )
        })?;
    let fb = framebuffer_from_dmabuf(
        &gpu.drm_fd,
        gbm,
        &dmabuf,
        slot.scanout_config.use_opaque,
        true,
    )
    .map_err(|err| {
        CompositedFrameError::FallbackToCpu(format!(
            "display GPU rejected render-allocated zero-copy DMA-BUF: {err}"
        ))
    })?;
    let arc_fb = Arc::new(fb);
    slot.cross_gpu
        .render_fb_cache
        .insert(staging_key, Arc::clone(&arc_fb));
    Ok((staging_key, arc_fb))
}

fn dup_optional_fd(fd: Option<&OwnedFd>) -> Result<Option<OwnedFd>, String> {
    let Some(fd) = fd else {
        return Ok(None);
    };
    fcntl_dupfd_cloexec(fd.as_fd(), 0)
        .map(Some)
        .map_err(|err| err.to_string())
}
