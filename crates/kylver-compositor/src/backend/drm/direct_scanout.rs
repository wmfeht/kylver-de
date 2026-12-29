// SPDX-License-Identifier: MIT

use std::{
    os::fd::{AsFd, OwnedFd},
    sync::Arc,
    time::Instant,
};

use kylver_core::WindowId;
use kylver_gpu::{
    ClientBufferId, DirectScanoutFallbackReason, OutputTransform, OverlayBlockerKind,
    OverlayPlaneAssignment, PanelId, ScanoutFormatModifier,
};
use smithay::{
    backend::{
        drm::{
            DrmError, PlaneConfig,
            exporter::{ExportBuffer, ExportFramebuffer},
            gbm::GbmFramebuffer,
        },
        renderer::utils::Buffer as RendererBuffer,
    },
    reexports::wayland_server::Resource,
    reexports::{
        drm::control::{framebuffer, plane},
        wayland_server::protocol::{wl_buffer::WlBuffer, wl_surface::WlSurface},
    },
    utils::{Rectangle, Transform},
    wayland::dmabuf::get_dmabuf,
};
use tracing::debug;

use super::{
    buffers::{PanelOverlayFbDevices, ensure_panel_overlay_framebuffer},
    cursor_plan::{is_drm_error_busy, is_io_error_busy},
    formats::extract_committed_wayland_buffer,
    planes::{
        DirectScanoutPlanesSpec, queue_direct_scanout_planes, queue_hdr_direct_scanout_planes,
    },
    runtime::{DrmOutputSlot, DrmRuntime, PresentedBuffer, PresentedFrame, slot_frame_interval},
    scanout_eval::inspect_surface_scanout_info,
    transforms::{PlaneTransformPlan, rect_to_physical_i32, resolve_plane_transform_for_buffer},
    vrr::{PreparedVrrCommit, prepare_slot_vrr_for_commit},
};
use crate::{
    presentation::{PendingPresentationFeedbacks, submit_drm_async_page_flip},
    syncobj::{
        DMA_BUF_SYNC_READ, DmabufSyncFileExport, export_dmabuf_planes_sync_file, poll_fd_ready,
        surface_commit_is_explicit, surface_sync_points, take_surface_sync_points,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DrmAsyncFlipAttemptArgs {
    pub(super) allow_async_flip: bool,
    pub(super) first_frame: bool,
    pub(super) commit_pending: bool,
    pub(super) surface_is_active: bool,
    pub(super) vrr_enabled: bool,
    pub(super) primary_kms_transform: Transform,
    pub(super) has_new_overlays: bool,
    pub(super) has_active_overlays: bool,
    pub(super) cursor_has_pending_atomic_update: bool,
    pub(super) primary_plane_has_damage_clips: bool,
    pub(super) driver_supports_async_flip: bool,
    pub(super) last_frame_direct_scanout: bool,
    pub(super) last_direct_scanout_format: Option<ScanoutFormatModifier>,
    pub(super) current_format: ScanoutFormatModifier,
    pub(super) format_rejected_for_async_flip: bool,
}

impl DrmAsyncFlipAttemptArgs {
    const fn surface_is_steady_for_async(self) -> bool {
        self.allow_async_flip
            && !self.first_frame
            && !self.commit_pending
            && self.surface_is_active
            && !self.vrr_enabled
            && matches!(self.primary_kms_transform, Transform::Normal)
    }

    const fn planes_are_clean_for_async(self) -> bool {
        !self.has_new_overlays
            && !self.has_active_overlays
            && !self.cursor_has_pending_atomic_update
            && !self.primary_plane_has_damage_clips
    }

    fn format_is_steady_for_async(self) -> bool {
        self.driver_supports_async_flip
            && self.last_frame_direct_scanout
            && self.last_direct_scanout_format == Some(self.current_format)
            && !self.format_rejected_for_async_flip
    }
}

#[must_use]
pub(super) fn can_attempt_drm_async_flip(args: DrmAsyncFlipAttemptArgs) -> bool {
    args.surface_is_steady_for_async()
        && args.planes_are_clean_for_async()
        && args.format_is_steady_for_async()
}

#[must_use]
pub(super) fn should_blacklist_async_flip_format(err: &std::io::Error) -> bool {
    !is_io_error_busy(err) && err.kind() != std::io::ErrorKind::WouldBlock
}

pub(super) struct DirectScanoutRequest<'a> {
    pub(super) window_id: WindowId,
    pub(super) buffer_id: ClientBufferId,
    pub(super) format: ScanoutFormatModifier,
    pub(super) overlays: &'a [OverlayPlaneAssignment],
    pub(super) allow_async_flip: bool,
    pub(super) desired_vrr: bool,
    pub(super) pointer_on_this_output: bool,
    pub(super) render_started_at: Instant,
}

struct PreparedPrimaryScanout {
    wl_surface: WlSurface,
    fb: Arc<GbmFramebuffer>,
    held_buffer: Option<RendererBuffer>,
    acquire_fence: Option<OwnedFd>,
    primary_transform_plan: PlaneTransformPlan,
    dmabuf: smithay::backend::allocator::dmabuf::Dmabuf,
    tap_meta: super::direct_scanout_tap::DirectScanoutTapMeta,
}

struct PreparedOverlayPlanes {
    held_overlay_fbs: Vec<Arc<GbmFramebuffer>>,
    assigned_overlay_handles: Vec<plane::Handle>,
    overlay_plane_configs: Vec<(plane::Handle, PlaneConfig<'static>)>,
    queued_overlay_dones: Vec<(PanelId, u32, u32)>,
}

pub(super) fn try_direct_scanout_frame_for_slot(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    req: DirectScanoutRequest<'_>,
) -> Result<bool, DirectScanoutFallbackReason> {
    if !req.overlays.is_empty() && slot.surface_is_legacy() {
        return Err(DirectScanoutFallbackReason::ObstructedByOverlay(
            OverlayBlockerKind::HudOrOsd,
        ));
    }

    let primary = prepare_primary_scanout(rt, slot, &req)?;
    let prepared_tap = super::direct_scanout_tap::prepare_direct_scanout_capture_tap(
        rt,
        slot,
        primary.tap_meta.clone(),
        &primary.dmabuf,
        primary.primary_transform_plan.kms_transform,
        primary.acquire_fence.as_ref(),
    )?;
    let overlays = prepare_direct_scanout_overlays(rt, slot, req.overlays)?;
    let cursor_was_active = slot.hw_cursor.is_active();
    let vrr_commit = prepare_slot_vrr_for_commit(slot, req.desired_vrr);

    let submit_res = submit_direct_scanout_commit(
        rt,
        slot,
        &req,
        CommitInputs {
            fb_handle: *primary.fb.as_ref().as_ref(),
            acquire_fence: primary.acquire_fence.as_ref(),
            primary_kms_transform: primary.primary_transform_plan.kms_transform,
            vrr_commit,
            overlay_plane_configs: overlays.overlay_plane_configs,
            assigned_overlay_handles: &overlays.assigned_overlay_handles,
        },
    );

    let was_async_flip = match submit_res {
        Ok(was_async) => was_async,
        Err((busy, err_msg)) => {
            return Err(handle_direct_scanout_queue_error(
                rt,
                slot,
                &req,
                QueueErrorContext {
                    busy,
                    err_msg,
                    fb_handle: *primary.fb.as_ref().as_ref(),
                    cursor_was_active,
                    primary_kms_transform: primary.primary_transform_plan.kms_transform,
                    queued_overlay_dones: overlays.queued_overlay_dones,
                },
            ));
        }
    };

    finalize_direct_scanout_slot(
        rt,
        slot,
        &req,
        FinalizedDirectScanout {
            wl_surface: primary.wl_surface,
            fb: primary.fb,
            held_buffer: primary.held_buffer,
            held_overlay_fbs: overlays.held_overlay_fbs,
            assigned_overlay_handles: overlays.assigned_overlay_handles,
            queued_overlay_dones: overlays.queued_overlay_dones,
            was_async_flip,
            tap_meta: primary.tap_meta,
        },
    );
    if let Some(tap) = prepared_tap {
        let _ = super::direct_scanout_tap::submit_direct_scanout_capture_tap(rt, slot, tap);
        return Ok(true);
    }
    Ok(false)
}

fn prepare_primary_scanout(
    rt: &mut DrmRuntime,
    slot: &DrmOutputSlot,
    req: &DirectScanoutRequest<'_>,
) -> Result<PreparedPrimaryScanout, DirectScanoutFallbackReason> {
    let wl_surface = rt
        .state
        .windows
        .get(&req.window_id)
        .and_then(|w| w.wl_surface())
        .ok_or(DirectScanoutFallbackReason::NoCandidate)?;
    let surface_info = inspect_surface_scanout_info(&wl_surface)
        .ok_or(DirectScanoutFallbackReason::NoCandidate)?;
    let primary_transform_plan = resolve_plane_transform_for_buffer(
        surface_info.buffer_transform,
        slot.output_transform(),
        &slot.primary_plane_supported_transforms,
    );
    if primary_transform_plan.pre_rotate != OutputTransform::Normal {
        return Err(DirectScanoutFallbackReason::TransformMismatch);
    }

    let (wl_buffer, held_buffer) = extract_committed_wayland_buffer(&wl_surface)
        .ok_or(DirectScanoutFallbackReason::NoCandidate)?;
    let dmabuf = get_dmabuf(&wl_buffer)
        .map_err(|_| DirectScanoutFallbackReason::UnsupportedFormatOrModifier)?
        .clone();
    let acquire_fence =
        export_direct_scanout_acquire_fence(slot, &wl_surface, &dmabuf, req.window_id)?;

    let dmabuf_size = {
        use smithay::backend::allocator::Buffer as _;
        let sz = dmabuf.size();
        (
            u32::try_from(sz.w.max(0)).unwrap_or(0),
            u32::try_from(sz.h.max(0)).unwrap_or(0),
        )
    };
    let (transfer, primaries, range_limited, source_max_nits) =
        super::scanout_eval::surface_tap_color_metadata(&wl_surface);
    let tap_meta = super::direct_scanout_tap::DirectScanoutTapMeta {
        window_id: req.window_id,
        buffer_id: req.buffer_id,
        wl_buffer: wl_buffer.clone(),
        format: req.format,
        size: dmabuf_size,
        source_transform: surface_info.buffer_transform,
        is_foreign_gpu: super::direct_scanout_tap::is_client_dmabuf_foreign_for_tap(
            rt, slot, req.format,
        ),
        is_implicit_sync: !surface_commit_is_explicit(&wl_surface),
        transfer,
        primaries,
        range_limited,
        foreign_staging_id: None,
        source_max_nits,
    };
    let fb = export_or_get_client_fb(rt, slot.gpu_node, req, wl_buffer)?;

    Ok(PreparedPrimaryScanout {
        wl_surface,
        fb,
        held_buffer,
        acquire_fence,
        primary_transform_plan,
        dmabuf,
        tap_meta,
    })
}

fn export_client_fb_on_gpu(
    gpu: &mut super::gpu_state::ActiveDrmGpu,
    req: &DirectScanoutRequest<'_>,
    wl_buffer: WlBuffer,
) -> Result<Arc<GbmFramebuffer>, DirectScanoutFallbackReason> {
    if let Some(cached) = gpu.client_fb_cache.get(req.buffer_id) {
        return Ok(Arc::clone(cached));
    }
    let exporter = gpu
        .exporter
        .as_ref()
        .ok_or(DirectScanoutFallbackReason::UnsupportedFormatOrModifier)?;
    let exported = exporter
        .add_framebuffer(&gpu.drm_fd, ExportBuffer::Wayland(&wl_buffer), false)
        .ok()
        .flatten()
        .or_else(|| {
            exporter
                .add_framebuffer(&gpu.drm_fd, ExportBuffer::Wayland(&wl_buffer), true)
                .ok()
                .flatten()
        });
    let Some(gbm_fb) = exported else {
        debug!(
            window_id = ?req.window_id,
            buffer_id = ?req.buffer_id,
            fourcc = format_args!("{:#010x}", req.format.fourcc),
            modifier = format_args!("{:#x}", req.format.modifier),
            "Direct Scanout client framebuffer export failed; falling back to compositing"
        );
        return Err(DirectScanoutFallbackReason::UnsupportedFormatOrModifier);
    };
    let fb_arc = Arc::new(gbm_fb);
    gpu.client_fb_cache
        .insert(req.buffer_id, Some(wl_buffer), Arc::clone(&fb_arc));
    Ok(fb_arc)
}

fn export_or_get_client_fb(
    rt: &mut DrmRuntime,
    gpu_node: smithay::backend::drm::DrmNode,
    req: &DirectScanoutRequest<'_>,
    wl_buffer: WlBuffer,
) -> Result<Arc<GbmFramebuffer>, DirectScanoutFallbackReason> {
    let gpu = rt
        .gpu_active_mut(gpu_node)
        .ok_or(DirectScanoutFallbackReason::UnsupportedFormatOrModifier)?;
    export_client_fb_on_gpu(gpu, req, wl_buffer)
}

fn export_direct_scanout_acquire_fence(
    slot: &DrmOutputSlot,
    wl_surface: &WlSurface,
    dmabuf: &smithay::backend::allocator::dmabuf::Dmabuf,
    window_id: WindowId,
) -> Result<Option<OwnedFd>, DirectScanoutFallbackReason> {
    let sync_points = surface_sync_points(wl_surface);
    if sync_points.acquire_point.is_some() {
        if !slot.supports_in_fence {
            debug!(
                ?window_id,
                "Direct Scanout client attached acquire sync point without atomic IN_FENCE_FD; falling back to compositing"
            );
            return Err(DirectScanoutFallbackReason::ExplicitSyncUnavailable);
        }
        return sync_points.export_acquire_sync_file().map_err(|err| {
            debug!(
                ?window_id,
                error = %err,
                "Direct Scanout acquire sync_file export failed; falling back to compositing"
            );
            DirectScanoutFallbackReason::ExplicitSyncUnavailable
        });
    }
    if surface_commit_is_explicit(wl_surface) {
        return Ok(None);
    }
    export_implicit_direct_scanout_acquire_fence(slot, dmabuf, window_id)
}

fn export_implicit_direct_scanout_acquire_fence(
    slot: &DrmOutputSlot,
    dmabuf: &smithay::backend::allocator::dmabuf::Dmabuf,
    window_id: WindowId,
) -> Result<Option<OwnedFd>, DirectScanoutFallbackReason> {
    let plane_fds: Vec<_> = dmabuf.handles().collect();
    match export_dmabuf_planes_sync_file(&plane_fds, DMA_BUF_SYNC_READ) {
        Ok(DmabufSyncFileExport::SyncFile(fd)) => {
            if slot.supports_in_fence {
                return Ok(Some(fd));
            }
            match poll_fd_ready(fd.as_fd(), Some(0)) {
                Ok(true) => Ok(None),
                _ => {
                    debug!(
                        ?window_id,
                        "Direct Scanout implicit-sync DMA-BUF is unsignaled without atomic IN_FENCE_FD; falling back to compositing"
                    );
                    Err(DirectScanoutFallbackReason::ExplicitSyncUnavailable)
                }
            }
        }
        Ok(DmabufSyncFileExport::Signaled | DmabufSyncFileExport::Unsupported) => Ok(None),
        Err(err) => {
            debug!(
                ?window_id,
                error = %err,
                "Direct Scanout implicit DMA-BUF sync_file export failed; falling back to compositing"
            );
            Err(DirectScanoutFallbackReason::ExplicitSyncUnavailable)
        }
    }
}

fn prepare_direct_scanout_overlays(
    rt: &mut DrmRuntime,
    slot: &DrmOutputSlot,
    overlays: &[OverlayPlaneAssignment],
) -> Result<PreparedOverlayPlanes, DirectScanoutFallbackReason> {
    let mut prepared = PreparedOverlayPlanes {
        held_overlay_fbs: Vec::with_capacity(overlays.len()),
        assigned_overlay_handles: Vec::with_capacity(overlays.len()),
        overlay_plane_configs: Vec::with_capacity(overlays.len()),
        queued_overlay_dones: Vec::new(),
    };

    for assignment in overlays {
        if let Err(reason) = prepare_single_overlay_plane(rt, slot, assignment, &mut prepared) {
            requeue_overlay_dones(&mut rt.state, prepared.queued_overlay_dones);
            return Err(reason);
        }
    }
    Ok(prepared)
}

fn requeue_overlay_dones(state: &mut crate::state::KylverState, dones: Vec<(PanelId, u32, u32)>) {
    for (pid, slot_idx, frame_seq) in dones {
        state.shell.queue_frame_done(pid, slot_idx, frame_seq);
    }
}

fn prepare_single_overlay_plane(
    rt: &mut DrmRuntime,
    slot: &DrmOutputSlot,
    assignment: &OverlayPlaneAssignment,
    prepared: &mut PreparedOverlayPlanes,
) -> Result<(), DirectScanoutFallbackReason> {
    let panel_id = PanelId(assignment.panel_id);
    let overlay_err =
        DirectScanoutFallbackReason::ObstructedByOverlay(OverlayBlockerKind::HudOrOsd);
    let overlay_handle = *slot
        .overlay_plane_handles
        .get(assignment.plane_index)
        .ok_or(overlay_err)?;
    let kms_transform = resolve_overlay_kms_transform(slot, assignment.plane_index)?;

    sync_promoted_overlay_panel(
        rt,
        slot.gpu_node,
        panel_id,
        &mut prepared.queued_overlay_dones,
    )?;

    let render_node = rt.render_node;
    let Some(gpu) = rt
        .gpus
        .get_mut(&slot.gpu_node)
        .and_then(super::gpu_state::DrmGpuSlot::active_mut)
    else {
        return Err(overlay_err);
    };
    let Some(gbm) = gpu.gbm.as_ref() else {
        return Err(overlay_err);
    };
    let (overlay_fb, src_w, src_h) = ensure_panel_overlay_framebuffer(
        PanelOverlayFbDevices {
            drm_fd: &gpu.drm_fd,
            gbm,
            render_node,
        },
        &rt.panel_host,
        &mut gpu.overlay_fb_cache,
        panel_id,
    )
    .ok_or_else(|| {
        debug!(
            ?panel_id,
            plane_index = assignment.plane_index,
            "overlay panel DMA-BUF framebuffer export failed; falling back to compositing"
        );
        overlay_err
    })?;

    let dst_rect = rect_to_physical_i32(assignment.dst_rect).ok_or(overlay_err)?;
    let overlay_fb_handle: framebuffer::Handle = *overlay_fb.as_ref().as_ref();
    prepared.held_overlay_fbs.push(overlay_fb);
    prepared.assigned_overlay_handles.push(overlay_handle);
    prepared.overlay_plane_configs.push((
        overlay_handle,
        PlaneConfig {
            src: Rectangle::from_size((f64::from(src_w), f64::from(src_h)).into()),
            dst: dst_rect,
            transform: kms_transform,
            alpha: 1.0,
            damage_clips: None,
            fb: overlay_fb_handle,
            fence: None,
        },
    ));
    Ok(())
}

fn resolve_overlay_kms_transform(
    slot: &DrmOutputSlot,
    plane_index: usize,
) -> Result<Transform, DirectScanoutFallbackReason> {
    let supported = slot
        .overlay_plane_supported_transforms
        .get(plane_index)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let plan = resolve_plane_transform_for_buffer(
        OutputTransform::Normal,
        slot.output_transform(),
        supported,
    );
    if plan.pre_rotate != OutputTransform::Normal {
        return Err(DirectScanoutFallbackReason::ObstructedByOverlay(
            OverlayBlockerKind::HudOrOsd,
        ));
    }
    Ok(plan.kms_transform)
}

fn sync_promoted_overlay_panel(
    rt: &mut DrmRuntime,
    gpu_node: smithay::backend::drm::DrmNode,
    panel_id: PanelId,
    queued_overlay_dones: &mut Vec<(PanelId, u32, u32)>,
) -> Result<(), DirectScanoutFallbackReason> {
    let overlay_err =
        DirectScanoutFallbackReason::ObstructedByOverlay(OverlayBlockerKind::HudOrOsd);
    let panel_sync = rt.state.shell.panel_mut(panel_id).map(|rec| {
        // Same physical render-target size as the composited path, so promotion to an
        // overlay plane never resizes (and re-renders) the panel's texture.
        let (width, height) = rec.physical_size();
        (
            rec.panel_key.clone(),
            width,
            height,
            rec.pending_ring.take(),
            rec.pending_commit,
        )
    });
    let Some((panel_key, width, height, pending_ring, pending_commit)) = panel_sync else {
        return Err(overlay_err);
    };

    if let Err(err) = ensure_overlay_panel_registered_and_sized(
        rt,
        gpu_node,
        panel_id,
        (panel_key, width, height),
    ) {
        if let Some(ring) = pending_ring
            && let Some(rec) = rt.state.shell.panel_mut(panel_id)
        {
            rec.pending_ring = Some(ring);
        }
        return Err(err);
    }
    if let Some(ring) = pending_ring
        && let Err(err) = rt.panel_host.attach_ring(panel_id, ring)
    {
        debug!(
            ?panel_id,
            error = %err,
            "promoted overlay panel ring attach failed; falling back to compositing"
        );
        return Err(overlay_err);
    }
    if let Some(commit) = pending_commit {
        ingest_overlay_panel_commit(rt, panel_id, commit, queued_overlay_dones)?;
    }
    Ok(())
}

fn ensure_overlay_panel_registered_and_sized(
    rt: &mut DrmRuntime,
    gpu_node: smithay::backend::drm::DrmNode,
    panel_id: PanelId,
    meta: (String, u32, u32),
) -> Result<(), DirectScanoutFallbackReason> {
    let (panel_key, width, height) = meta;
    let overlay_err =
        DirectScanoutFallbackReason::ObstructedByOverlay(OverlayBlockerKind::HudOrOsd);
    if rt.panel_host.panel(panel_id).is_none()
        && let Err(err) = rt
            .panel_host
            .register_panel(panel_id, panel_key, width, height)
    {
        debug!(
            ?panel_id,
            error = %err,
            "promoted overlay panel registration failed; falling back to compositing"
        );
        return Err(overlay_err);
    }
    let needs_resize = rt
        .panel_host
        .panel(panel_id)
        .is_some_and(|s| s.width() != width || s.height() != height);
    if needs_resize {
        if let Err(err) = rt.panel_host.resize(panel_id, width, height) {
            debug!(
                ?panel_id,
                width,
                height,
                error = %err,
                "promoted overlay panel resize failed; falling back to compositing"
            );
            return Err(overlay_err);
        }
        if let Some(gpu) = rt.gpu_active_mut(gpu_node) {
            gpu.overlay_fb_cache.remove(&panel_id);
        }
    }
    Ok(())
}

pub(super) fn record_overlay_commit_outcome(
    state: &mut crate::state::KylverState,
    panel_id: PanelId,
    frame_seq: u32,
    encoded: bool,
) {
    let Some(rec) = state.shell.panel_mut(panel_id) else {
        return;
    };
    rec.pending_commit = None;
    rec.last_frame_seq = Some(frame_seq);
    if !encoded {
        rec.freshness.discard_pending();
        return;
    }
    let blocked = rec.protection.blocked();
    rec.protection.encoded();
    rec.protection.finish(true);
    let protection_cleared = blocked && !rec.protection.blocked();
    let revealed = rec.freshness.mark_encoded();
    let structure_changed = revealed || protection_cleared;
    if rec.visible && structure_changed {
        state.bump_structure();
    }
}

pub(super) fn finalize_overlay_commit_ingest(
    state: &mut crate::state::KylverState,
    panel_id: PanelId,
    frame_seq: u32,
    ingest: Result<bool, kylver_gpu::GpuError>,
) -> Result<(), DirectScanoutFallbackReason> {
    if let Err(err) = ingest {
        debug!(
            ?panel_id,
            error = %err,
            "promoted overlay panel commit ingest failed; falling back to compositing"
        );
        return Err(DirectScanoutFallbackReason::ObstructedByOverlay(
            OverlayBlockerKind::HudOrOsd,
        ));
    }

    record_overlay_commit_outcome(state, panel_id, frame_seq, matches!(ingest, Ok(true)));
    Ok(())
}

fn ingest_overlay_panel_commit(
    rt: &mut DrmRuntime,
    panel_id: PanelId,
    commit: kylver_protocol::shm_ring::FrameCommitMeta,
    queued_overlay_dones: &mut Vec<(PanelId, u32, u32)>,
) -> Result<(), DirectScanoutFallbackReason> {
    let superseded_commits = rt
        .state
        .shell
        .panel_mut(panel_id)
        .map(|rec| std::mem::take(&mut rec.superseded_atlas_commits))
        .unwrap_or_default();
    let synced_superseded = queue_superseded_overlay_commits(rt, panel_id, superseded_commits);

    let ingest = rt.panel_host.ingest_commit(panel_id, &commit);
    if let Err(reason) =
        finalize_overlay_commit_ingest(&mut rt.state, panel_id, commit.frame_seq, ingest)
    {
        ack_overlay_panel_commits_immediately(&rt.state, panel_id, &synced_superseded);
        return Err(reason);
    }

    for superseded in synced_superseded {
        queued_overlay_dones.push((panel_id, superseded.slot_idx, superseded.frame_seq));
    }
    queued_overlay_dones.push((panel_id, commit.slot_idx, commit.frame_seq));
    Ok(())
}

fn queue_superseded_overlay_commits(
    rt: &mut DrmRuntime,
    panel_id: PanelId,
    superseded_commits: Vec<kylver_protocol::shm_ring::FrameCommitMeta>,
) -> Vec<kylver_protocol::shm_ring::FrameCommitMeta> {
    let mut synced = Vec::with_capacity(superseded_commits.len());
    for superseded in superseded_commits {
        if let Err(err) = rt.panel_host.queue_commit(panel_id, superseded) {
            debug!(
                ?panel_id,
                frame_seq = superseded.frame_seq,
                error = %err,
                "skipping faulty superseded overlay panel atlas commit"
            );
            ack_overlay_panel_commits_immediately(&rt.state, panel_id, &[superseded]);
        } else {
            synced.push(superseded);
        }
    }
    synced
}

fn ack_overlay_panel_commits_immediately(
    state: &crate::state::KylverState,
    panel_id: PanelId,
    commits: &[kylver_protocol::shm_ring::FrameCommitMeta],
) {
    let Some(rec) = state.shell.panel(panel_id) else {
        return;
    };
    if !rec.resource.is_alive() {
        return;
    }
    for commit in commits {
        rec.resource.frame_done(commit.slot_idx, commit.frame_seq);
    }
}

struct CommitInputs<'a> {
    fb_handle: framebuffer::Handle,
    acquire_fence: Option<&'a OwnedFd>,
    primary_kms_transform: Transform,
    vrr_commit: PreparedVrrCommit,
    overlay_plane_configs: Vec<(plane::Handle, PlaneConfig<'static>)>,
    assigned_overlay_handles: &'a [plane::Handle],
}

fn submit_direct_scanout_commit(
    rt: &DrmRuntime,
    slot: &mut DrmOutputSlot,
    req: &DirectScanoutRequest<'_>,
    inputs: CommitInputs<'_>,
) -> Result<bool, (bool, String)> {
    let async_flip_caps = rt.slot_async_flip_caps(slot);
    let can_attempt_async_flip = can_attempt_drm_async_flip(DrmAsyncFlipAttemptArgs {
        allow_async_flip: req.allow_async_flip,
        first_frame: slot.first_frame,
        commit_pending: slot.has_pending_modeset_commit() || inputs.vrr_commit.toggled,
        surface_is_active: slot.surface_is_active(),
        vrr_enabled: slot.vrr.is_active() || inputs.vrr_commit.target_enabled,
        primary_kms_transform: inputs.primary_kms_transform,
        has_new_overlays: !req.overlays.is_empty(),
        has_active_overlays: !slot.active_overlay_planes.is_empty(),
        cursor_has_pending_atomic_update: slot.hw_cursor.has_pending_atomic_update(),
        primary_plane_has_damage_clips: slot.primary_plane_has_damage_clips,
        driver_supports_async_flip: slot.async_flip_capable(async_flip_caps),
        last_frame_direct_scanout: slot.last_frame_direct_scanout,
        last_direct_scanout_format: slot.last_direct_scanout_format,
        current_format: req.format,
        format_rejected_for_async_flip: slot.rejected_async_flip_formats.contains(&req.format),
    });

    let Some(gpu) = rt.gpu_active(slot.gpu_node) else {
        return Err((false, DrmError::DeviceInactive.to_string()));
    };
    if can_attempt_async_flip && try_submit_async_flip(&gpu.drm, slot, req, &inputs) {
        return Ok(true);
    }

    let Some(surface) = slot.drm_surface.as_ref() else {
        return Err((false, DrmError::DeviceInactive.to_string()));
    };
    let output_size = slot.physical_size_u32();
    let cursor_plane_state = slot.hw_cursor.atomic_plane_state();
    let spec = DirectScanoutPlanesSpec {
        vrr_commit: inputs.vrr_commit,
        output_size,
        primary_fb: inputs.fb_handle,
        primary_transform: inputs.primary_kms_transform,
        primary_fence: inputs.acquire_fence.map(AsFd::as_fd),
        primary_damage_clips: None,
        overlay_plane_configs: inputs.overlay_plane_configs,
        previously_active_overlays: &slot.active_overlay_planes,
        assigned_overlay_handles: inputs.assigned_overlay_handles,
        cursor_plane_state,
        first_frame: slot.first_frame,
    };
    if slot.hdr_enabled {
        queue_hdr_direct_scanout_planes(&gpu.drm, slot.crtc, surface, &mut slot.vrr, spec)
            .map_err(|err| {
                (
                    matches!(err, super::hdr::commit::HdrPlaneCommitError::Busy),
                    err.to_string(),
                )
            })?;
    } else {
        queue_direct_scanout_planes(surface, &mut slot.vrr, spec)
            .map_err(|err| (is_drm_error_busy(&err), err.to_string()))?;
    }
    Ok(false)
}

fn try_submit_async_flip(
    drm: &smithay::backend::drm::DrmDevice,
    slot: &mut DrmOutputSlot,
    req: &DirectScanoutRequest<'_>,
    inputs: &CommitInputs<'_>,
) -> bool {
    let Some(primary_plane) = slot.surface_plane() else {
        return false;
    };
    match submit_drm_async_page_flip(
        drm,
        slot.surface_is_legacy(),
        slot.crtc,
        primary_plane,
        slot.primary_async_props,
        inputs.fb_handle,
        inputs.acquire_fence.map(AsFd::as_fd),
    ) {
        Ok(()) => true,
        Err(err) => {
            if should_blacklist_async_flip_format(&err) {
                slot.rejected_async_flip_formats.insert(req.format);
            }
            debug!(
                window_id = ?req.window_id,
                connector = %slot.name,
                fb = ?inputs.fb_handle,
                fourcc = format_args!("{:#010x}", req.format.fourcc),
                modifier = format_args!("{:#x}", req.format.modifier),
                error = %err,
                "DRM async page flip rejected; retrying synchronized page flip on same frame"
            );
            false
        }
    }
}

struct QueueErrorContext {
    busy: bool,
    err_msg: String,
    fb_handle: framebuffer::Handle,
    cursor_was_active: bool,
    primary_kms_transform: Transform,
    queued_overlay_dones: Vec<(PanelId, u32, u32)>,
}

fn handle_direct_scanout_queue_error(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    req: &DirectScanoutRequest<'_>,
    ctx: QueueErrorContext,
) -> DirectScanoutFallbackReason {
    let output_transform = slot.output_transform();
    debug!(
        window_id = ?req.window_id,
        connector = %slot.name,
        fb = ?ctx.fb_handle,
        overlay_count = req.overlays.len(),
        error = %ctx.err_msg,
        "Direct Scanout DRM queue failed; falling back to compositing on same frame"
    );
    requeue_overlay_dones(&mut rt.state, ctx.queued_overlay_dones);
    let busy = ctx.busy;

    if is_non_busy_cursor_only_failure(req.overlays.is_empty(), ctx.cursor_was_active, busy) {
        if slot.hw_cursor.handle_atomic_commit_error() {
            debug!(
                connector = %slot.name,
                ?output_transform,
                "hardware cursor plane rejected rotated atomic commit during Direct Scanout; downgraded cursor to pre-rotated sprite"
            );
        }
        return DirectScanoutFallbackReason::SoftwareCursorActive;
    }
    if !req.overlays.is_empty() {
        record_rejected_overlay_transforms(slot, req.overlays, output_transform, busy);
        return DirectScanoutFallbackReason::ObstructedByOverlay(OverlayBlockerKind::HudOrOsd);
    }
    if !busy && ctx.primary_kms_transform != Transform::Normal {
        slot.primary_plane_supported_transforms
            .retain(|&t| t != output_transform);
    }
    DirectScanoutFallbackReason::UnsupportedFormatOrModifier
}

const fn is_non_busy_cursor_only_failure(
    no_overlays: bool,
    cursor_was_active: bool,
    busy: bool,
) -> bool {
    no_overlays && cursor_was_active && !busy
}

fn record_rejected_overlay_transforms(
    slot: &mut DrmOutputSlot,
    overlays: &[OverlayPlaneAssignment],
    output_transform: OutputTransform,
    busy: bool,
) {
    if busy || output_transform == OutputTransform::Normal {
        return;
    }
    for assignment in overlays {
        if let Some(supported) = slot
            .overlay_plane_supported_transforms
            .get_mut(assignment.plane_index)
        {
            supported.retain(|&t| t != output_transform);
        }
    }
    debug!(
        connector = %slot.name,
        ?output_transform,
        overlay_count = overlays.len(),
        "cached rejected non-Normal transform on DRM overlay planes to prevent per-frame atomic commit failures"
    );
}

struct FinalizedDirectScanout {
    wl_surface: WlSurface,
    fb: Arc<GbmFramebuffer>,
    held_buffer: Option<RendererBuffer>,
    held_overlay_fbs: Vec<Arc<GbmFramebuffer>>,
    assigned_overlay_handles: Vec<plane::Handle>,
    queued_overlay_dones: Vec<(PanelId, u32, u32)>,
    was_async_flip: bool,
    tap_meta: super::direct_scanout_tap::DirectScanoutTapMeta,
}

fn finalize_direct_scanout_slot(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    req: &DirectScanoutRequest<'_>,
    done: FinalizedDirectScanout,
) {
    // Consume the snapshotted sync points now that Direct Scanout succeeded so they are never
    // re-waited on a future composited frame. Move release_point into DirectScanoutRelease so
    // it signals exactly once when the next VBlank retires this frame, on Drop, or on explicit drain.
    let sync_points = take_surface_sync_points(&done.wl_surface);
    let release = crate::syncobj::DirectScanoutRelease::new(sync_points.release_point);

    let feedbacks = PendingPresentationFeedbacks::collect_for_output(
        &rt.state,
        slot.output_id,
        slot.mirror_of,
        req.pointer_on_this_output,
        true,
        done.was_async_flip,
    );

    slot.pending_overlay_frame_dones
        .extend(done.queued_overlay_dones);
    slot.active_overlay_planes = done.assigned_overlay_handles;
    if !done.was_async_flip {
        slot.hw_cursor.mark_atomic_commit_applied();
        slot.primary_plane_has_damage_clips = false;
    }
    // Direct Scanout bypasses our composited swapchain, so reset composited damage history and
    // swapchain buffer ages for a clean full redraw whenever returning to compositing.
    slot.damage_tracker.invalidate_full();
    slot.rendered.clear();
    slot.rendered.record_window_commit(
        req.window_id,
        crate::state::surface_content_commit_seq(&done.wl_surface),
    );
    for overlay in req.overlays {
        slot.rendered
            .record_panel(&rt.state, PanelId(overlay.panel_id));
    }
    let receipts = slot.take_receipts(rt);
    let rendered = std::mem::take(&mut slot.rendered);
    super::runtime::replace_slot_pending_frame(
        slot,
        PresentedFrame::new(
            PresentedBuffer::DirectScanout {
                _fb: done.fb,
                _overlay_fbs: done.held_overlay_fbs,
                _held_buffer: done.held_buffer,
                release,
                tap_meta: Some(done.tap_meta),
            },
            feedbacks,
            rendered,
            receipts,
        ),
        &rt.loop_handle,
        &mut rt.pending_release_syncs,
    );
    slot.vblank_pending = true;
    record_direct_scanout_hit(rt, slot);
    slot.last_frame_async_flip = done.was_async_flip;
    slot.async_flip_idle_cb.reset();
    slot.last_direct_scanout_format = Some(req.format);
    let frame_interval = slot_frame_interval(slot);
    let sched_cfg = rt.effective_frame_scheduling_config();
    slot.scheduler.record_frame_submitted(
        req.render_started_at,
        Instant::now(),
        frame_interval,
        sched_cfg,
        done.was_async_flip || slot.vrr.is_active(),
        true,
    );
    slot.busy_retry_at = None;
    slot.first_frame = false;
    slot.locked_frame_pending = false;
    slot.session_lock_frame_pending = false;
    slot.needs_redraw = false;
}

fn record_direct_scanout_hit(rt: &mut DrmRuntime, slot: &mut DrmOutputSlot) {
    slot.direct_scanout_hits = slot.direct_scanout_hits.saturating_add(1);
    super::gpu_telemetry::sync_output_direct_scanout_hits(
        &mut rt.state,
        slot.output_id,
        slot.direct_scanout_hits,
    );
}
