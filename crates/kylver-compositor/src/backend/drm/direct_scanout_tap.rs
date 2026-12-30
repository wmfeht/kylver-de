// SPDX-License-Identifier: MIT

use std::{
    collections::HashSet,
    os::fd::{AsFd, OwnedFd},
};

use kylver_core::{OutputId, WindowId};
use kylver_gpu::{
    ClientBufferId, ClientDmabufDesc, DirectScanoutFallbackReason, DmabufPlaneDesc,
    ForeignCopyRequest, GpuError, MAX_DMABUF_PLANES, OutputTransform, ScanoutFormatModifier,
    ScanoutPrimaries, ScanoutTransfer, VulkanHostContext, select_foreign_copy_linear_pitch,
    src_fourcc_swaps_rb, wgpu,
};
use smithay::{
    backend::allocator::{Buffer as AllocatorBuffer, dmabuf::Dmabuf},
    reexports::{rustix::io::fcntl_dupfd_cloexec, wayland_server::protocol::wl_buffer::WlBuffer},
    utils::Transform,
    wayland::dmabuf::get_dmabuf,
};
use tracing::{debug, warn};

use super::runtime::{DrmOutputSlot, DrmRuntime, PresentedBuffer};
use crate::{
    backend::scene::{StageBSceneHost, output_has_non_tap_capture_blocker},
    image_capture::AsyncCaptureContext,
    state::KylverState,
    syncobj::{
        DMA_BUF_SYNC_READ, dmabuf_format_allowed_for_import, import_dmabuf_planes_sync_file,
        poll_fd_ready,
    },
};

#[derive(Clone)]
pub(super) struct DirectScanoutTapMeta {
    pub(super) window_id: WindowId,
    pub(super) buffer_id: ClientBufferId,
    pub(super) wl_buffer: WlBuffer,
    pub(super) format: ScanoutFormatModifier,
    pub(super) size: (u32, u32),
    pub(super) source_transform: OutputTransform,
    pub(super) is_foreign_gpu: bool,
    pub(super) is_implicit_sync: bool,
    pub(super) transfer: ScanoutTransfer,
    pub(super) primaries: ScanoutPrimaries,
    pub(super) range_limited: bool,
    pub(super) foreign_staging_id: Option<u64>,
    pub(super) source_max_nits: Option<f32>,
}

pub(super) struct PreparedCaptureTap {
    pub(super) meta: DirectScanoutTapMeta,
    tap_acquire_fd: Option<OwnedFd>,
}

struct ForeignTapCopy {
    pool_key: u64,
    slot_index: usize,
    staging_id: u64,
    d_copy_done_sync_fd: Option<OwnedFd>,
}

enum ForeignTapOutcome {
    NotForeign,
    ReuseCached,
    Backpressure,
    Failed,
    Copied(ForeignTapCopy),
}

#[must_use]
pub(super) fn output_has_capture_due_for_tap(state: &KylverState, output_id: OutputId) -> bool {
    state.has_due_output_image_copy_captures_for_output(output_id)
        || state.capture.has_recording_due_for_output(output_id)
}

#[must_use]
pub(super) fn slot_supports_capture_tap_feedback(
    rt: &DrmRuntime,
    slot: &DrmOutputSlot,
    logical_output: OutputId,
) -> bool {
    let output_color_ok = (slot.hdr_enabled || !slot.has_ctm_color_override)
        && !slot.output_hdr_shader_override_active(&rt.state);
    let no_non_tap_blocker = !output_has_non_tap_capture_blocker(
        &rt.state,
        logical_output,
        rt.scene.has_frozen_frames(),
    );
    slot.mirror_of.is_none()
        && !rt.slot_uses_cpu_fallback(slot)
        && (slot.output_transform() == OutputTransform::Normal || rt.scene.has_capture_context())
        && output_color_ok
        && no_non_tap_blocker
}

#[must_use]
pub(super) fn is_client_dmabuf_foreign_for_tap(
    rt: &DrmRuntime,
    slot: &DrmOutputSlot,
    format: ScanoutFormatModifier,
) -> bool {
    slot.gpu_node != rt.primary_node
        && !dmabuf_format_allowed_for_import(
            format.fourcc,
            format.modifier,
            rt.state.render_sampleable_formats(),
            &[],
        )
}

fn import_client_dmabuf_for_tap(
    scene: &mut StageBSceneHost,
    ctx: &VulkanHostContext,
    buffer_id: ClientBufferId,
    dmabuf: &Dmabuf,
    format: ScanoutFormatModifier,
) -> Result<(wgpu::Texture, wgpu::TextureFormat, (u32, u32)), DirectScanoutFallbackReason> {
    let sz = dmabuf.size();
    let (width, height) = (
        u32::try_from(sz.w.max(0)).unwrap_or(0),
        u32::try_from(sz.h.max(0)).unwrap_or(0),
    );
    if width == 0 || height == 0 {
        return Err(DirectScanoutFallbackReason::UnsupportedFormatOrModifier);
    }
    let mut planes = Vec::with_capacity(dmabuf.num_planes().min(MAX_DMABUF_PLANES));
    for ((fd, offset), stride) in dmabuf
        .handles()
        .zip(dmabuf.offsets())
        .zip(dmabuf.strides())
        .take(MAX_DMABUF_PLANES)
    {
        planes.push(DmabufPlaneDesc { fd, offset, stride });
    }
    let desc = ClientDmabufDesc {
        width,
        height,
        fourcc: format.fourcc,
        modifier: format.modifier,
        planes: &planes,
    };
    let imported = scene
        .dmabuf_cache
        .get_or_import(ctx, buffer_id, &desc)
        .map_err(|err| {
            debug!(
                ?buffer_id,
                fourcc = format_args!("{:#010x}", format.fourcc),
                modifier = format_args!("{:#x}", format.modifier),
                error = %err,
                "Direct Scanout capture tap DMA-BUF import failed on primary GPU"
            );
            DirectScanoutFallbackReason::UnsupportedFormatOrModifier
        })?;
    let usage = imported.texture().usage();
    let needs_sampling =
        src_fourcc_swaps_rb(format.fourcc) || !usage.contains(wgpu::TextureUsages::COPY_SRC);
    if needs_sampling && !usage.contains(wgpu::TextureUsages::TEXTURE_BINDING) {
        return Err(DirectScanoutFallbackReason::UnsupportedFormatOrModifier);
    }
    Ok((
        imported.texture().clone(),
        imported.format().wgpu_format,
        (imported.width(), imported.height()),
    ))
}

pub(super) fn prepare_direct_scanout_capture_tap(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    meta: DirectScanoutTapMeta,
    dmabuf: &Dmabuf,
    primary_kms_transform: Transform,
    kms_acquire_fence: Option<&OwnedFd>,
) -> Result<Option<PreparedCaptureTap>, DirectScanoutFallbackReason> {
    if !output_has_capture_due_for_tap(&rt.state, slot.output_id) {
        return Ok(None);
    }
    let rotated = primary_kms_transform != Transform::Normal
        || meta.source_transform != OutputTransform::Normal;
    if rotated && !rt.scene.has_capture_context() {
        return Err(DirectScanoutFallbackReason::TransformMismatch);
    }
    if slot.mirror_of.is_some() || slot.rejected_capture_tap_formats.contains(&meta.format) {
        return Err(DirectScanoutFallbackReason::UnsupportedFormatOrModifier);
    }
    let output_color_ok = (slot.hdr_enabled || !slot.has_ctm_color_override)
        && !slot.output_hdr_shader_override_active(&rt.state);
    let surface_color_ok = matches!(
        meta.transfer,
        ScanoutTransfer::Sdr | ScanoutTransfer::St2084Pq
    ) && !meta.range_limited;
    if !output_color_ok || !surface_color_ok {
        debug!(
            output_id = ?slot.output_id,
            window_id = ?meta.window_id,
            transfer = ?meta.transfer,
            primaries = ?meta.primaries,
            range_limited = meta.range_limited,
            source_max_nits = ?meta.source_max_nits,
            "Direct Scanout capture tap rejected due to unsupported output or surface color state"
        );
        return Err(DirectScanoutFallbackReason::ColorSpaceOrHdrTransformRequiresComposite);
    }

    if meta.is_foreign_gpu {
        let can_reverse_copy = rt
            .gpu_active(slot.gpu_node)
            .and_then(|g| g.transfer_ctx.as_ref())
            .is_some_and(|t| !t.is_device_lost())
            && rt.panel_host.context().supports_dmabuf_export()
            && !rt
                .panel_host
                .context()
                .capabilities()
                .is_software_rasterizer
            && select_foreign_copy_linear_pitch(meta.size.0, meta.format.fourcc).is_some();
        if !can_reverse_copy {
            slot.rejected_capture_tap_formats.insert(meta.format);
            return Err(DirectScanoutFallbackReason::UnsupportedFormatOrModifier);
        }
    } else if let Err(reason) = import_client_dmabuf_for_tap(
        &mut rt.scene,
        rt.panel_host.context(),
        meta.buffer_id,
        dmabuf,
        meta.format,
    ) {
        slot.rejected_capture_tap_formats.insert(meta.format);
        return Err(reason);
    }

    let tap_acquire_fd = match kms_acquire_fence {
        Some(fd) => Some(fcntl_dupfd_cloexec(fd.as_fd(), 0).map_err(|err| {
            debug!(error = %err, "failed to dup client acquire fence for Direct Scanout tap");
            DirectScanoutFallbackReason::ExplicitSyncUnavailable
        })?),
        None => None,
    };

    Ok(Some(PreparedCaptureTap {
        meta,
        tap_acquire_fd,
    }))
}

fn attach_fence_to_slot_frame(
    slot: &mut DrmOutputSlot,
    is_implicit_sync: bool,
    wl_buffer: &WlBuffer,
    fence: OwnedFd,
) {
    if is_implicit_sync && let Ok(dmabuf) = get_dmabuf(wl_buffer) {
        let plane_fds: Vec<_> = dmabuf.handles().collect();
        if let Err(err) =
            import_dmabuf_planes_sync_file(&plane_fds, fence.as_fd(), DMA_BUF_SYNC_READ)
        {
            warn!(
                error = %err,
                "failed to inject DMA_BUF_SYNC_READ into implicit Direct Scanout client buffer"
            );
        }
    }
    let frame = slot.pending_frame.as_mut().or(slot.current_frame.as_mut());
    if let Some(PresentedBuffer::DirectScanout { release, .. }) = frame.map(|f| &mut f.buffer)
        && let Err(err) = release.attach_capture_fence(fence)
    {
        warn!(error = %err, "failed to attach capture release fence to DirectScanoutRelease");
    }
}

fn store_foreign_r_done(
    rt: &mut DrmRuntime,
    gpu_node: smithay::backend::drm::DrmNode,
    target: (u64, usize),
    r_done_fd: Option<&OwnedFd>,
) {
    if let Some(tctx) = rt
        .gpu_active_mut(gpu_node)
        .and_then(|g| g.transfer_ctx.as_mut())
    {
        let dup_fd = r_done_fd.and_then(|fd| fcntl_dupfd_cloexec(fd.as_fd(), 0).ok());
        tctx.store_foreign_copy_r_done_sync_fd(target.0, target.1, dup_fd);
    }
}

fn try_run_foreign_tap_copy(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    tap: &mut PreparedCaptureTap,
    reuse_cached: bool,
) -> ForeignTapOutcome {
    if !tap.meta.is_foreign_gpu {
        return ForeignTapOutcome::NotForeign;
    }
    if reuse_cached && rt.scene.dmabuf_cache.contains(tap.meta.buffer_id) {
        return ForeignTapOutcome::ReuseCached;
    }
    let Ok(dmabuf) = get_dmabuf(&tap.meta.wl_buffer).cloned() else {
        return ForeignTapOutcome::Failed;
    };
    let planes: Vec<_> = dmabuf
        .handles()
        .zip(dmabuf.offsets())
        .zip(dmabuf.strides())
        .take(MAX_DMABUF_PLANES)
        .map(|((fd, offset), stride)| DmabufPlaneDesc { fd, offset, stride })
        .collect();
    let desc = kylver_gpu::TransferDmabufDesc {
        width: tap.meta.size.0,
        height: tap.meta.size.1,
        fourcc: tap.meta.format.fourcc,
        modifier: tap.meta.format.modifier,
        planes: &planes,
    };
    let copy_res = {
        let Some(tctx) = rt
            .gpu_active_mut(slot.gpu_node)
            .and_then(|g| g.transfer_ctx.as_mut())
            .filter(|t| !t.is_device_lost())
        else {
            return ForeignTapOutcome::Failed;
        };
        tctx.try_copy_foreign_client_to_linear(ForeignCopyRequest {
            pool_key: tap.meta.window_id.0,
            client_key: tap.meta.buffer_id.0,
            client_desc: &desc,
            client_acquire_sync_fd: tap.tap_acquire_fd.take(),
        })
    };
    match copy_res {
        Ok(None) => {
            debug!(
                output_id = ?slot.output_id,
                window_id = ?tap.meta.window_id,
                "Direct Scanout foreign capture tap skipped due to staging backpressure"
            );
            ForeignTapOutcome::Backpressure
        }
        Ok(Some(copied)) => {
            if let Some(old_id) = copied.evicted_staging_id {
                let _ = rt.scene.dmabuf_cache.evict_foreign_staging(&[old_id]);
            }
            let staging_plane = [DmabufPlaneDesc {
                fd: copied.dmabuf_fd.as_fd(),
                offset: u32::try_from(copied.offset).unwrap_or(0),
                stride: u32::try_from(copied.row_pitch).unwrap_or(0),
            }];
            let staging_desc = ClientDmabufDesc {
                width: copied.width,
                height: copied.height,
                fourcc: copied.fourcc,
                modifier: copied.modifier,
                planes: &staging_plane,
            };
            if let Some(rel_fd) = copied.client_release_sync_fd {
                attach_fence_to_slot_frame(
                    slot,
                    tap.meta.is_implicit_sync,
                    &tap.meta.wl_buffer,
                    rel_fd,
                );
            }
            if let Err(err) = rt.scene.dmabuf_cache.bind_foreign_staging(
                rt.panel_host.context(),
                (tap.meta.buffer_id, copied.staging_id),
                &staging_desc,
            ) {
                warn!(
                    buffer_id = ?tap.meta.buffer_id,
                    error = %err,
                    "failed to bind Direct Scanout foreign tap linear staging on primary GPU"
                );
                store_foreign_r_done(
                    rt,
                    slot.gpu_node,
                    (tap.meta.window_id.0, copied.slot_index),
                    None,
                );
                return ForeignTapOutcome::Failed;
            }
            ForeignTapOutcome::Copied(ForeignTapCopy {
                pool_key: tap.meta.window_id.0,
                slot_index: copied.slot_index,
                staging_id: copied.staging_id,
                d_copy_done_sync_fd: copied.d_copy_done_sync_fd,
            })
        }
        Err(err) => {
            if let Some(old_id) = err.evicted_staging_id {
                let _ = rt.scene.dmabuf_cache.evict_foreign_staging(&[old_id]);
            }
            if let Some(rel_fd) = err.submitted_sync_fd {
                attach_fence_to_slot_frame(
                    slot,
                    tap.meta.is_implicit_sync,
                    &tap.meta.wl_buffer,
                    rel_fd,
                );
            }
            warn!(
                output_id = ?slot.output_id,
                window_id = ?tap.meta.window_id,
                error = %err.error,
                "Direct Scanout foreign capture tap copy failed after KMS commit; skipping tap"
            );
            ForeignTapOutcome::Failed
        }
    }
}

fn resolve_tap_source_texture(
    rt: &mut DrmRuntime,
    meta: &DirectScanoutTapMeta,
) -> Option<(wgpu::Texture, wgpu::TextureFormat, (u32, u32))> {
    if let Some(imported) = rt.scene.dmabuf_cache.get(meta.buffer_id) {
        return Some((
            imported.texture().clone(),
            imported.format().wgpu_format,
            (imported.width(), imported.height()),
        ));
    }
    if meta.is_foreign_gpu {
        return None;
    }
    let dmabuf = get_dmabuf(&meta.wl_buffer).ok()?;
    import_client_dmabuf_for_tap(
        &mut rt.scene,
        rt.panel_host.context(),
        meta.buffer_id,
        dmabuf,
        meta.format,
    )
    .ok()
}

fn record_tap_stats(rt: &mut DrmRuntime, slot: &mut DrmOutputSlot) {
    slot.scanout_stats.record_capture_tap();
    rt.scene.scanout_stats.record_capture_tap();
    rt.wgpu_maintenance.mark_dirty();
}

fn finalize_tap_syncs(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    meta: &DirectScanoutTapMeta,
    foreign_copy: Option<&ForeignTapCopy>,
    extra_rec_release_fd: Option<OwnedFd>,
) {
    let pending_syncs = rt
        .state
        .image_capture
        .take_pending_dmabuf_sync_registrations();
    if pending_syncs.is_empty() && extra_rec_release_fd.is_none() {
        if let Some(copy) = foreign_copy {
            store_foreign_r_done(rt, slot.gpu_node, (copy.pool_key, copy.slot_index), None);
        }
        return;
    }
    let mut merged_r_done: Option<OwnedFd> = None;
    for (_, sync_fd) in &pending_syncs {
        if let Ok(dup_fd) = fcntl_dupfd_cloexec(sync_fd.as_fd(), 0) {
            attach_fence_to_slot_frame(slot, meta.is_implicit_sync, &meta.wl_buffer, dup_fd);
        }
        if foreign_copy.is_some()
            && !matches!(poll_fd_ready(sync_fd.as_fd(), Some(0)), Ok(true))
            && let Ok(dup_r) = fcntl_dupfd_cloexec(sync_fd.as_fd(), 0)
        {
            merged_r_done = match merged_r_done.take() {
                None => Some(dup_r),
                Some(prev) => crate::syncobj::merge_sync_files(prev.as_fd(), dup_r.as_fd())
                    .ok()
                    .or(Some(dup_r)),
            };
        }
    }
    if let Some(rec_fd) = extra_rec_release_fd {
        if foreign_copy.is_some()
            && !matches!(poll_fd_ready(rec_fd.as_fd(), Some(0)), Ok(true))
            && let Ok(dup_r) = fcntl_dupfd_cloexec(rec_fd.as_fd(), 0)
        {
            merged_r_done = match merged_r_done.take() {
                None => Some(dup_r),
                Some(prev) => crate::syncobj::merge_sync_files(prev.as_fd(), dup_r.as_fd())
                    .ok()
                    .or(Some(dup_r)),
            };
        }
        attach_fence_to_slot_frame(slot, meta.is_implicit_sync, &meta.wl_buffer, rec_fd);
    }
    if let Some(copy) = foreign_copy {
        store_foreign_r_done(
            rt,
            slot.gpu_node,
            (copy.pool_key, copy.slot_index),
            merged_r_done.as_ref(),
        );
    }
    super::event_loop::register_dmabuf_sync_jobs(rt, pending_syncs);
    record_tap_stats(rt, slot);
}

fn submit_tap_inner(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    mut tap: PreparedCaptureTap,
    reuse_cached_foreign: bool,
) -> Result<(), GpuError> {
    let foreign_copy = match try_run_foreign_tap_copy(rt, slot, &mut tap, reuse_cached_foreign) {
        ForeignTapOutcome::NotForeign | ForeignTapOutcome::ReuseCached => None,
        ForeignTapOutcome::Backpressure | ForeignTapOutcome::Failed => return Ok(()),
        ForeignTapOutcome::Copied(copy) => Some(copy),
    };
    if let Some(ref copy) = foreign_copy {
        tap.meta.foreign_staging_id = Some(copy.staging_id);
        let frame = slot.pending_frame.as_mut().or(slot.current_frame.as_mut());
        if let Some(PresentedBuffer::DirectScanout {
            tap_meta: Some(meta),
            ..
        }) = frame.map(|f| &mut f.buffer)
        {
            meta.foreign_staging_id = Some(copy.staging_id);
        }
    }
    let Some((src_tex, src_fmt, src_size)) = resolve_tap_source_texture(rt, &tap.meta) else {
        if let Some(ref copy) = foreign_copy {
            store_foreign_r_done(rt, slot.gpu_node, (copy.pool_key, copy.slot_index), None);
        }
        return Ok(());
    };
    let acquire_fd = foreign_copy
        .as_ref()
        .and_then(|c| c.d_copy_done_sync_fd.as_ref())
        .and_then(|fd| fcntl_dupfd_cloexec(fd.as_fd(), 0).ok())
        .or_else(|| tap.tap_acquire_fd.take());
    if let Some(fd) = acquire_fd
        && !matches!(poll_fd_ready(fd.as_fd(), Some(0)), Ok(true))
    {
        rt.scene.set_pending_tap_acquire_fd(Some(fd));
    }

    let dmabuf_for_fused = (!tap.meta.is_foreign_gpu && rt.scene.has_capture_context())
        .then(|| get_dmabuf(&tap.meta.wl_buffer).cloned().ok())
        .flatten();
    let fused_planes: Vec<DmabufPlaneDesc<'_>> = dmabuf_for_fused
        .as_ref()
        .map(|dmabuf| {
            dmabuf
                .handles()
                .zip(dmabuf.offsets())
                .zip(dmabuf.strides())
                .take(MAX_DMABUF_PLANES)
                .map(|((fd, offset), stride)| DmabufPlaneDesc { fd, offset, stride })
                .collect()
        })
        .unwrap_or_default();
    let mut source_surface = if let Some(ref dmabuf) = dmabuf_for_fused {
        let sz = dmabuf.size();
        let mut src =
            kylver_gpu::CaptureSourceSurface::from_dmabuf(kylver_gpu::CaptureSourceDmabuf {
                cache_key: tap.meta.buffer_id.0,
                desc: kylver_gpu::ScanoutDmabufDesc {
                    width: u32::try_from(sz.w.max(0)).unwrap_or(src_size.0),
                    height: u32::try_from(sz.h.max(0)).unwrap_or(src_size.1),
                    fourcc: tap.meta.format.fourcc,
                    modifier: tap.meta.format.modifier,
                    planes: &fused_planes,
                },
                ready_sync_fd: None,
                source_transform: tap.meta.source_transform,
                transfer: tap.meta.transfer,
            });
        src.wgpu_texture = Some((&src_tex, src_fmt, src_size));
        src
    } else {
        kylver_gpu::CaptureSourceSurface::from_wgpu(&src_tex, src_fmt, src_size)
    };
    source_surface = source_surface.with_src_swap_rb(src_fourcc_swaps_rb(tap.meta.format.fourcc));
    let recording_source = if rt
        .state
        .capture
        .has_recording_due_for_output(slot.output_id)
    {
        let mut rec_src = if let Some(ref dmabuf) = dmabuf_for_fused {
            let sz = dmabuf.size();
            let mut src =
                kylver_gpu::CaptureSourceSurface::from_dmabuf(kylver_gpu::CaptureSourceDmabuf {
                    cache_key: tap.meta.buffer_id.0,
                    desc: kylver_gpu::ScanoutDmabufDesc {
                        width: u32::try_from(sz.w.max(0)).unwrap_or(src_size.0),
                        height: u32::try_from(sz.h.max(0)).unwrap_or(src_size.1),
                        fourcc: tap.meta.format.fourcc,
                        modifier: tap.meta.format.modifier,
                        planes: &fused_planes,
                    },
                    ready_sync_fd: None,
                    source_transform: tap.meta.source_transform,
                    transfer: tap.meta.transfer,
                });
            src.wgpu_texture = Some((&src_tex, src_fmt, src_size));
            src
        } else {
            kylver_gpu::CaptureSourceSurface::from_wgpu(&src_tex, src_fmt, src_size)
        };
        rec_src = rec_src.with_src_swap_rb(src_fourcc_swaps_rb(tap.meta.format.fourcc));
        Some(rec_src)
    } else {
        None
    };
    rt.state.process_image_copy_captures_async_for_output(
        &mut rt.scene,
        &mut rt.panel_host,
        Some(slot.output_id),
        None,
        false,
        false,
        AsyncCaptureContext {
            explicit_sync: Some(&mut rt.explicit_sync),
            source_surface: Some(source_surface),
            source_pin: None,
            pinned_slots: Some(&mut rt.pinned_slots),
            skip_outputs: None,
        },
    );
    let rec_release_fd = rt.state.process_recording_tap_for_output(
        &mut rt.scene,
        &mut rt.panel_host,
        slot.output_id,
        recording_source,
        &mut rt.explicit_sync,
    );
    let _ = rt.scene.take_pending_tap_acquire_fd();
    finalize_tap_syncs(rt, slot, &tap.meta, foreign_copy.as_ref(), rec_release_fd);
    Ok(())
}

pub(super) fn submit_direct_scanout_capture_tap(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    tap: PreparedCaptureTap,
) -> Result<(), GpuError> {
    submit_tap_inner(rt, slot, tap, false)
}

pub(super) fn tap_idle_direct_scanout_slot(rt: &mut DrmRuntime, output_id: OutputId) -> bool {
    let Some(mut slot) = rt.outputs.remove(&output_id) else {
        return false;
    };
    let eligible = slot.is_active()
        && slot.last_frame_direct_scanout
        && output_has_capture_due_for_tap(&rt.state, output_id)
        && slot_supports_capture_tap_feedback(rt, &slot, slot.mirror_of.unwrap_or(output_id));
    let meta = eligible
        .then(|| {
            slot.pending_frame
                .as_ref()
                .or(slot.current_frame.as_ref())
                .and_then(|frame| match &frame.buffer {
                    PresentedBuffer::DirectScanout { tap_meta, .. } => tap_meta.clone(),
                    _ => None,
                })
        })
        .flatten();
    let Some(meta) = meta else {
        rt.outputs.insert(output_id, slot);
        return false;
    };
    let _ = submit_tap_inner(
        rt,
        &mut slot,
        PreparedCaptureTap {
            meta,
            tap_acquire_fd: None,
        },
        true,
    );
    rt.outputs.insert(output_id, slot);
    true
}

pub(super) fn tap_idle_direct_scanout_outputs(
    rt: &mut DrmRuntime,
    handled_outputs: &mut HashSet<OutputId>,
) -> bool {
    let candidates: Vec<OutputId> = rt
        .outputs
        .iter()
        .filter(|(oid, slot)| {
            !handled_outputs.contains(oid)
                && slot.is_active()
                && slot.last_frame_direct_scanout
                && output_has_capture_due_for_tap(&rt.state, **oid)
        })
        .map(|(&oid, _)| oid)
        .collect();
    let mut tapped_any = false;
    for output_id in candidates {
        if tap_idle_direct_scanout_slot(rt, output_id) {
            handled_outputs.insert(output_id);
            tapped_any = true;
        }
    }
    tapped_any
}
