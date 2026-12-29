// SPDX-License-Identifier: MIT

use kylver_gpu::wgpu;
use std::{
    os::fd::{AsFd, OwnedFd},
    sync::Arc,
    time::Instant,
};

use kylver_gpu::{
    AcquireSyncHandle, CopyExecutionRequest, GpuError, ReleaseSyncHandle, StagingAcquireSpec,
    StagingFormatRequest, TransferDmabufDesc, TransferRect, VulkanTransferContext,
    select_staging_fourcc, wait_sync_fd_blocking,
};
use smithay::{
    backend::allocator::{Buffer, Slot, dmabuf::AsDmabuf, gbm::GbmBuffer},
    backend::drm::{DrmNode, PlaneDamageClips, gbm::GbmFramebuffer},
    reexports::drm::control::framebuffer,
};
use tracing::warn;

use super::{
    cross_gpu::{
        CrossGpuWaitTarget, recover_secondary_gpu_device_lost, select_cross_gpu_wait_target,
    },
    explicit_sync::{
        attach_release_sync_fd_to_clients, collect_composited_sync_batch_for_output,
        signal_all_client_releases,
    },
    gpu_state::DrmGpuSlot,
    hdr::commit::{
        UnifiedModesetCommitParams, UnifiedModesetError, UnifiedModesetFailureAction,
        handle_unified_modeset_failure, submit_unified_modeset_commit,
    },
    implicit_sync::{
        CompositedSyncBatch, attach_release_sync_fd_to_implicit_dmabufs,
        prepare_batch_acquire_waits,
    },
    render::CompositedRenderContext,
    render_composited::{
        DmabufQueueInputs, acquire_gbm_slot_and_fb, build_dmabuf_damage_clips_blob,
        build_slot_render_target_spec_with_swap_rb, queue_dmabuf_slot_planes,
        slot_include_software_cursor,
    },
    runtime::{
        CompositedFrameError, DrmOutputSlot, DrmRuntime, PresentedBuffer, PresentedFrame,
        slot_frame_interval,
    },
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StagingReleaseAction {
    SubmitBarrierAndSignal,
    SubmitBarrierOnly,
    SubmitEmptyAndSignal,
    KeepFallback,
}

pub(super) const fn classify_staging_release_action(
    has_rel_cmd: bool,
    has_release_signal: bool,
) -> StagingReleaseAction {
    match (has_rel_cmd, has_release_signal) {
        (true, true) => StagingReleaseAction::SubmitBarrierAndSignal,
        (true, false) => StagingReleaseAction::SubmitBarrierOnly,
        (false, true) => StagingReleaseAction::SubmitEmptyAndSignal,
        (false, false) => StagingReleaseAction::KeepFallback,
    }
}

pub(super) const fn compute_modeset_post_state(
    rearmed_recovery: bool,
    desired_vrr: bool,
) -> (bool, bool, bool) {
    // Returns (hdr_needs_modeset_commit, set_needs_redraw, set_first_frame) matching render_composited.rs.
    if rearmed_recovery {
        (true, true, true)
    } else {
        (false, desired_vrr, false)
    }
}

fn wait_display_sync_fd(connector_name: &str, fd: OwnedFd) {
    match wait_sync_fd_blocking(fd.as_fd(), Some(DISPLAY_FENCE_WAIT_TIMEOUT_MS)) {
        Ok(true) => {}
        Ok(false) => {
            warn!(
                connector = %connector_name,
                timeout_ms = DISPLAY_FENCE_WAIT_TIMEOUT_MS,
                "timed out waiting on display GPU d_done_sync_fd; continuing without stalling render GPU"
            );
        }
        Err(err) => {
            warn!(
                connector = %connector_name,
                error = %err,
                "error polling display GPU d_done_sync_fd"
            );
        }
    }
}

pub(super) struct PassTarget<'a> {
    pub(super) view: &'a wgpu::TextureView,
    pub(super) texture: &'a wgpu::Texture,
    pub(super) format: wgpu::TextureFormat,
    pub(super) include_cursor: bool,
    pub(super) scanout_slot: Option<&'a kylver_gpu::ScanoutSlot>,
    pub(super) slot_key: u64,
    pub(super) target_source_key: Option<(u64, u64)>,
}

pub(super) struct PassRequest<'a> {
    pub(super) client_syncs: &'a [SurfaceSyncPoints],
    pub(super) waits: Vec<AcquireSyncHandle>,
    pub(super) signal: Option<ReleaseSyncHandle>,
    pub(super) label: &'static str,
}

pub(super) struct SlotRenderState<'a> {
    pub(super) backdrop_blur: &'a mut kylver_gpu::BackdropBlurPipeline,
    pub(super) rendered: &'a mut crate::presentation::FrameContents,
    pub(super) damage_tracker: &'a mut crate::backend::damage::OutputDamageTracker,
}

pub(super) fn execute_target_scene_pass(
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

fn prepare_gpu_blit_sync_handles(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    sync_batch: &CompositedSyncBatch,
) -> Result<(Vec<AcquireSyncHandle>, Option<ReleaseSyncHandle>), CompositedFrameError> {
    let (mut acquire_waits, release_signal) = match prepare_sync_handles(rt, sync_batch) {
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

pub(super) fn render_gpu_blit_cross_gpu_frame(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    ctx: CompositedRenderContext,
) -> Result<(), CompositedFrameError> {
    let gpu_node = slot.gpu_node;
    let (gbm_slot, fb_handle, slot_key) = acquire_gbm_slot_and_fb(rt, slot)?;
    let output_u32 = slot.physical_size_u32();
    let render_fourcc = choose_staging_format(rt, slot, gpu_node)?;
    let lease = acquire_staging_lease_avoiding(
        rt,
        slot,
        gpu_node,
        ((output_u32, render_fourcc), (None, None)),
    )?;

    let scene_output_id = slot.mirror_of.unwrap_or(slot.output_id);
    let sync_batch = collect_composited_sync_batch_for_output(
        &rt.state,
        scene_output_id,
        ctx.pointer_on_this_output,
    );
    let (acquire_waits, release_signal) = prepare_gpu_blit_sync_handles(rt, slot, &sync_batch)?;

    let rendered = render_scene_into_staging_slot(
        rt,
        slot,
        ctx,
        StagingRenderArgs {
            staging_idx: lease.slot_index,
            output_u32,
            sync_batch,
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
    copy_and_flip_gpu_blit_frame(
        rt,
        slot,
        ctx,
        (
            (
                (gpu_node, lease.slot_index),
                (gbm_slot, fb_handle, slot_key),
                output_u32,
            ),
            rendered,
        ),
    )
}

type GpuBlitFlipTarget = (
    (DrmNode, usize),
    (Slot<GbmBuffer>, framebuffer::Handle, u64),
    (u32, u32),
);

fn copy_and_flip_gpu_blit_frame(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    ctx: CompositedRenderContext,
    (((gpu_node, staging_idx), (gbm_slot, fb_handle, slot_key), output_u32), rendered): (
        GpuBlitFlipTarget,
        StagingRenderOutput,
    ),
) -> Result<(), CompositedFrameError> {
    let (d_done_fd, guard_fd) = execute_display_copy(
        rt,
        slot,
        DisplayCopyArgs {
            gpu_node,
            staging_idx,
            gbm_slot: &gbm_slot,
            slot_key,
            output_u32,
            frame_damage: &rendered.frame_damage,
            r_done_fd: rendered.r_done_fd,
        },
    )?;
    slot.cross_gpu
        .staging_ring
        .store_d_done_sync_fd(staging_idx, guard_fd);
    slot.cross_gpu
        .damage_age
        .record_write(slot_key, &rendered.frame_damage, output_u32);

    submit_cross_gpu_display_flip(
        rt,
        slot,
        ctx,
        CrossGpuFlipArgs {
            buffer: CrossGpuFlipBuffer::Gbm(gbm_slot),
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

type AcquireShapeAndBusy = (((u32, u32), u32), (Option<u64>, Option<u64>));

pub(super) fn acquire_staging_lease_avoiding(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    gpu_node: DrmNode,
    req: AcquireShapeAndBusy,
) -> Result<kylver_gpu::StagingSlotLease, CompositedFrameError> {
    let (((width, height), fourcc), busy_keys) = req;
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
        .acquire_slot_avoiding(
            rt.panel_host.context(),
            (
                StagingAcquireSpec {
                    width,
                    height,
                    fourcc,
                    d_device_lost,
                },
                busy_keys,
            ),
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

pub(super) struct StagingRenderArgs {
    pub(super) staging_idx: usize,
    pub(super) output_u32: (u32, u32),
    pub(super) sync_batch: CompositedSyncBatch,
    pub(super) acquire_waits: Vec<AcquireSyncHandle>,
    pub(super) release_signal: Option<ReleaseSyncHandle>,
    pub(super) wait_d_done_fd: Option<OwnedFd>,
}

pub(super) struct StagingRenderOutput {
    pub(super) r_done_fd: Option<OwnedFd>,
    pub(super) damage_plan: Option<OutputFrameDamagePlan>,
    pub(super) frame_damage: Vec<TransferRect>,
}

fn import_or_wait_d_done_fd(
    rt: &mut DrmRuntime,
    connector_name: &str,
    wait_d_done_fd: Option<OwnedFd>,
) -> Option<AcquireSyncHandle> {
    let fd = wait_d_done_fd?;
    if !rt.explicit_sync.is_explicit() {
        wait_display_sync_fd(connector_name, fd);
        return None;
    }
    let fallback_fd = smithay::reexports::rustix::io::fcntl_dupfd_cloexec(fd.as_fd(), 0).ok();
    match rt.explicit_sync.import_acquire_sync_fd(fd) {
        Ok(handle) => Some(handle),
        Err(err) => {
            warn!(
                connector = %connector_name,
                error = %err,
                "failed to import d_done_sync_fd into ExplicitSyncPool; waiting synchronously"
            );
            if let Some(wait_fd) = fallback_fd {
                wait_display_sync_fd(connector_name, wait_fd);
            }
            None
        }
    }
}

fn cancel_staging_sync_handles(rt: &mut DrmRuntime, args: &mut StagingRenderArgs) {
    for w in std::mem::take(&mut args.acquire_waits) {
        rt.explicit_sync.cancel_acquire(w);
    }
    if let Some(sig) = args.release_signal.take() {
        rt.explicit_sync.cancel_release(sig);
    }
}

fn submit_staging_acquire_barrier(
    rt: &mut DrmRuntime,
    acq_cmd: Option<wgpu::CommandBuffer>,
    d_done_wait: Option<AcquireSyncHandle>,
    args: &mut StagingRenderArgs,
) -> Result<(), CompositedFrameError> {
    match (acq_cmd, d_done_wait) {
        (Some(cmd), Some(wait)) => {
            // Submit the acquire barrier in the same batch that waits on d_done_sync_fd so
            // UNDEFINED -> COLOR_ATTACHMENT_OPTIMAL / external -> local_qf never races D's read.
            let res = rt.explicit_sync.submit_wgpu_with_sync(
                rt.panel_host.context(),
                [cmd],
                vec![wait],
                None,
            );
            if let Err(err) = res {
                cancel_staging_sync_handles(rt, args);
                signal_all_client_releases(&args.sync_batch.explicit);
                return Err(match err {
                    GpuError::DeviceLost => CompositedFrameError::DeviceLost,
                    other => CompositedFrameError::RetryLater(format!(
                        "staging acquire barrier wait submit failed: {other}"
                    )),
                });
            }
        }
        (None, Some(wait)) => args.acquire_waits.push(wait),
        (Some(cmd), None) => {
            let _ = rt.panel_host.context().queue().submit([cmd]);
        }
        (None, None) => {}
    }
    Ok(())
}

pub(super) fn render_scene_into_staging_slot(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    ctx: CompositedRenderContext,
    mut args: StagingRenderArgs,
) -> Result<StagingRenderOutput, CompositedFrameError> {
    let Some(acq_cmd) = slot
        .cross_gpu
        .staging_ring
        .slot(args.staging_idx)
        .map(|s| s.encode_acquire_on_render(rt.panel_host.context()))
    else {
        cancel_staging_sync_handles(rt, &mut args);
        signal_all_client_releases(&args.sync_batch.explicit);
        return Err(CompositedFrameError::FallbackToCpu(
            "staging slot missing after acquire".to_owned(),
        ));
    };
    let d_done_wait = import_or_wait_d_done_fd(rt, &slot.name, args.wait_d_done_fd.take());
    submit_staging_acquire_barrier(rt, acq_cmd, d_done_wait, &mut args)?;
    let (sync_outcome, damage_plan) = match run_staging_scene_pass(rt, slot, ctx, &mut args) {
        Ok(res) => res,
        Err(err) => {
            cancel_staging_sync_handles(rt, &mut args);
            return Err(err);
        }
    };
    let rel_cmd = slot
        .cross_gpu
        .staging_ring
        .slot(args.staging_idx)
        .and_then(|s| s.encode_release_on_render(rt.panel_host.context()));
    let r_done_outcome = submit_staging_release_barrier(
        rt,
        rel_cmd,
        (args.release_signal, sync_outcome),
        &args.sync_batch.explicit,
    )?;
    if let Some(s) = slot.cross_gpu.staging_ring.slot_mut(args.staging_idx) {
        s.mark_contents_defined();
    }
    let frame_damage = damage_rects_from_plan(damage_plan.as_ref());
    Ok(StagingRenderOutput {
        r_done_fd: extract_r_done_fd(rt, r_done_outcome, args.sync_batch),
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
    let Some(staging_slot) = slot.cross_gpu.staging_ring.slot(args.staging_idx) else {
        signal_all_client_releases(&args.sync_batch.explicit);
        return Err(CompositedFrameError::FallbackToCpu(
            "staging slot missing during render".to_owned(),
        ));
    };
    let target_spec = build_slot_render_target_spec_with_swap_rb(
        slot,
        ctx.logical_rect,
        args.output_u32,
        staging_slot.format_info().swaps_red_blue(),
    );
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
        client_syncs: &args.sync_batch.explicit,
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
    let action = classify_staging_release_action(rel_cmd.is_some(), release_signal.is_some());
    let (cmd, sig) = match (action, rel_cmd, release_signal) {
        (StagingReleaseAction::SubmitBarrierAndSignal, Some(cmd), Some(sig)) => (cmd, sig),
        (StagingReleaseAction::SubmitBarrierOnly, Some(cmd), None) => {
            let _ = rt.panel_host.context().queue().submit([cmd]);
            return Ok(fallback_outcome);
        }
        (StagingReleaseAction::SubmitEmptyAndSignal, None, Some(sig)) => {
            // Do not cancel `sig` into an unsynchronized handoff; signal via a zero-barrier command buffer.
            let empty_cmd = rt
                .panel_host
                .context()
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kylver-cross-gpu-staging-signal"),
                })
                .finish();
            (empty_cmd, sig)
        }
        _ => return Ok(fallback_outcome),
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
            // `run_staging_scene_pass` already submitted commands sampling client buffers; wait
            // for GPU completion before explicit/implicit releases fire on error return.
            let _ = rt.panel_host.context().device().poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            });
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

fn extract_scanout_planes(
    dmabuf: &smithay::backend::allocator::dmabuf::Dmabuf,
) -> Vec<kylver_gpu::DmabufPlaneDesc<'_>> {
    dmabuf
        .handles()
        .zip(dmabuf.offsets())
        .zip(dmabuf.strides())
        .take(kylver_gpu::MAX_DMABUF_PLANES)
        .map(|((fd, offset), stride)| kylver_gpu::DmabufPlaneDesc { fd, offset, stride })
        .collect()
}

fn execute_display_copy(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    args: DisplayCopyArgs<'_>,
) -> Result<(Option<OwnedFd>, Option<OwnedFd>), CompositedFrameError> {
    let scanout_dmabuf = args.gbm_slot.export().map_err(|err| {
        CompositedFrameError::FallbackToCpu(format!("display GBM export failed: {err}"))
    })?;
    let scanout_planes = extract_scanout_planes(&scanout_dmabuf);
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
    let clear_scanout_cache = slot.cross_gpu.pending_scanout_cache_clear;
    let mut cleared_scanout_cache = false;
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
        if clear_scanout_cache {
            tctx.clear_imported_scanout_images();
            cleared_scanout_cache = true;
        }
        tctx.execute_copy(CopyExecutionRequest {
            staging_key,
            staging_desc,
            scanout_slot_key: args.slot_key,
            scanout_desc: &scanout_desc,
            damage_rects: &rects,
            r_done_sync_fd: args.r_done_fd,
        })
    });
    if cleared_scanout_cache {
        slot.cross_gpu.pending_scanout_cache_clear = false;
    }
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

pub(super) fn prepare_sync_handles(
    rt: &mut DrmRuntime,
    sync_batch: &CompositedSyncBatch,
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

pub(super) fn extract_r_done_fd(
    rt: &mut DrmRuntime,
    sync_outcome: StageBExplicitSyncOutcome,
    sync_batch: CompositedSyncBatch,
) -> Option<OwnedFd> {
    let CompositedSyncBatch {
        explicit: client_syncs,
        implicit: implicit_dmabufs,
    } = sync_batch;
    match sync_outcome {
        StageBExplicitSyncOutcome::SyncFd(master_fd) => {
            attach_release_sync_fd_to_clients(
                &mut rt.pending_release_syncs,
                client_syncs,
                &master_fd,
            );
            attach_release_sync_fd_to_implicit_dmabufs(
                &rt.loop_handle,
                &mut rt.pending_release_syncs,
                implicit_dmabufs,
                &master_fd,
            );
            Some(master_fd)
        }
        StageBExplicitSyncOutcome::AlreadySignaled => {
            signal_all_client_releases(&client_syncs);
            drop(implicit_dmabufs);
            None
        }
        StageBExplicitSyncOutcome::NotSignaled => {
            if !implicit_dmabufs.is_empty() {
                let _ = rt.panel_host.context().device().poll(wgpu::PollType::Wait {
                    submission_index: None,
                    timeout: None,
                });
            }
            signal_all_client_releases(&client_syncs);
            drop(implicit_dmabufs);
            None
        }
    }
}

pub(super) enum CrossGpuFlipBuffer {
    Gbm(Slot<GbmBuffer>),
    RenderZeroCopy {
        staging_key: u64,
        fb: Arc<GbmFramebuffer>,
    },
}

pub(super) struct CrossGpuFlipArgs {
    pub(super) buffer: CrossGpuFlipBuffer,
    pub(super) fb_handle: framebuffer::Handle,
    pub(super) output_u32: (u32, u32),
    pub(super) d_done_sync_fd: Option<OwnedFd>,
    pub(super) damage_plan: Option<OutputFrameDamagePlan>,
}

struct SubmittedCrossGpuFrame {
    args: CrossGpuFlipArgs,
    feedbacks: PendingPresentationFeedbacks,
    damage_clips_blob: Option<PlaneDamageClips>,
    cursor_failed: bool,
}

fn record_cross_gpu_frame_submitted(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    ctx: CompositedRenderContext,
    submitted: SubmittedCrossGpuFrame,
) {
    slot.primary_plane_has_damage_clips = submitted.damage_clips_blob.is_some();
    if let Some(plan) = submitted.args.damage_plan {
        slot.damage_tracker.commit(plan.pending_commit);
    } else {
        slot.damage_tracker.invalidate_full();
    }
    slot.active_overlay_planes.clear();
    let presented_buffer = match submitted.args.buffer {
        CrossGpuFlipBuffer::Gbm(gbm_slot) => {
            if let Some(swapchain) = slot.gbm_swapchain.as_mut() {
                swapchain.submitted(&gbm_slot);
            }
            PresentedBuffer::CompositedGbm { _slot: gbm_slot }
        }
        CrossGpuFlipBuffer::RenderZeroCopy { staging_key, fb } => {
            PresentedBuffer::CompositedRenderZeroCopy {
                staging_key,
                _fb: fb,
            }
        }
    };
    let receipts = slot.take_receipts(rt);
    let rendered = std::mem::take(&mut slot.rendered);
    super::runtime::replace_slot_pending_frame(
        slot,
        PresentedFrame::composited(
            presented_buffer,
            submitted.feedbacks,
            rendered,
            receipts,
            submitted.damage_clips_blob,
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
    slot.needs_redraw = submitted.cursor_failed;
}

pub(super) fn submit_cross_gpu_display_flip(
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
    record_cross_gpu_frame_submitted(
        rt,
        slot,
        ctx,
        SubmittedCrossGpuFrame {
            args,
            feedbacks,
            damage_clips_blob,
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
    record_cross_gpu_frame_submitted(
        rt,
        slot,
        ctx,
        SubmittedCrossGpuFrame {
            args,
            feedbacks,
            damage_clips_blob: None,
            cursor_failed: outcome.cursor_failed,
        },
    );
    let desired_vrr = slot.desired_vrr(&rt.state);
    let (keep_modeset, set_redraw, set_first_frame) =
        compute_modeset_post_state(outcome.rearmed_recovery, desired_vrr);
    slot.hdr_needs_modeset_commit = keep_modeset;
    if set_redraw {
        slot.needs_redraw = true;
    }
    if set_first_frame {
        slot.first_frame = true;
    }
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
