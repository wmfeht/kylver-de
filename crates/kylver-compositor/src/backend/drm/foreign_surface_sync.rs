// SPDX-License-Identifier: MIT

use std::{
    collections::HashSet,
    os::fd::{AsFd, OwnedFd},
};

use kylver_core::{DmabufFormatPair, WindowId};
use kylver_gpu::{
    AcquireSyncHandle, ClientBufferId, ClientDmabufDesc, DmabufPlaneDesc, ExplicitSyncPool,
    ForeignCopyRequest, GpuError, MAX_DMABUF_PLANES, TransferDmabufDesc, VulkanTransferContext,
};
use smithay::{
    backend::{
        allocator::{Buffer as _, dmabuf::Dmabuf},
        renderer::utils::with_renderer_surface_state,
    },
    reexports::wayland_server::{Resource, protocol::wl_surface::WlSurface},
    wayland::dmabuf::{DmabufFeedback, get_dmabuf},
};
use tracing::{debug, warn};

use super::{
    dmabuf_feedback_sync::logical_output_for_slot,
    formats::extract_committed_wayland_buffer,
    gpu_state::DrmGpuSlot,
    runtime::{DrmOutputSlot, DrmRuntime},
};
use crate::syncobj::{
    PendingReleaseSyncQueue, SurfaceSyncPoints, dmabuf_format_allowed_for_import,
    revoke_surface_dmabuf_feedback, take_surface_sync_points,
};

pub(super) const MAX_LOGGED_LATE_FOREIGN_BUFFERS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LateForeignBufferOutcome {
    RetainLastGood {
        revoked_feedback: bool,
        signaled_release: bool,
        logged_warning: bool,
    },
}

pub(super) struct LateForeignBufferContext<'a> {
    pub(super) surface: &'a WlSurface,
    pub(super) buffer_id: ClientBufferId,
    pub(super) default_feedback: Option<&'a DmabufFeedback>,
    pub(super) sync_points: &'a SurfaceSyncPoints,
}

pub(super) fn record_late_foreign_buffer_log(
    logged_buffers: &mut HashSet<ClientBufferId>,
    buffer_id: ClientBufferId,
) -> bool {
    if logged_buffers.contains(&buffer_id) {
        return false;
    }
    if logged_buffers.len() >= MAX_LOGGED_LATE_FOREIGN_BUFFERS {
        logged_buffers.clear();
    }
    logged_buffers.insert(buffer_id)
}

pub(super) fn handle_late_foreign_buffer(
    ctx: LateForeignBufferContext<'_>,
    logged_buffers: &mut HashSet<ClientBufferId>,
) -> LateForeignBufferOutcome {
    let logged_warning = record_late_foreign_buffer_log(logged_buffers, ctx.buffer_id);
    if logged_warning {
        warn!(
            buffer_id = ?ctx.buffer_id,
            "late foreign DMA-BUF attached after secondary GPU unavailable; revoking Tranche 0 and signaling release immediately"
        );
    }
    let revoked_feedback = ctx.default_feedback.is_some();
    revoke_surface_dmabuf_feedback(ctx.surface, ctx.default_feedback);
    let signaled_release = match ctx.sync_points.signal_release() {
        Ok(signaled) => signaled,
        Err(err) => {
            debug!(
                buffer_id = ?ctx.buffer_id,
                error = %err,
                "failed to signal release point for late foreign DMA-BUF"
            );
            false
        }
    };
    LateForeignBufferOutcome::RetainLastGood {
        revoked_feedback,
        signaled_release,
        logged_warning,
    }
}

pub(super) const fn should_run_foreign_reverse_copy(
    last_copied: Option<(ClientBufferId, Option<u64>)>,
    buffer_id: ClientBufferId,
    current_commit: Option<u64>,
    cache_contains_buffer: bool,
) -> bool {
    if !cache_contains_buffer {
        return true;
    }
    let Some(commit) = current_commit else {
        return true;
    };
    !matches!(last_copied, Some((last_id, Some(last_commit))) if last_id.0 == buffer_id.0 && last_commit == commit)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReverseCopyReleaseAction {
    AttachSubmittedSyncFd,
    SignalImmediately,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ReverseCopyFinalizationPlan {
    pub(super) revoke_feedback: bool,
    pub(super) release_action: ReverseCopyReleaseAction,
}

pub(super) const fn plan_reverse_copy_finalization(
    copy_submitted: bool,
    import_succeeded: bool,
) -> ReverseCopyFinalizationPlan {
    if copy_submitted && import_succeeded {
        return ReverseCopyFinalizationPlan {
            revoke_feedback: false,
            release_action: ReverseCopyReleaseAction::AttachSubmittedSyncFd,
        };
    }
    let release_action = if copy_submitted {
        ReverseCopyReleaseAction::AttachSubmittedSyncFd
    } else {
        ReverseCopyReleaseAction::SignalImmediately
    };
    ReverseCopyFinalizationPlan {
        revoke_feedback: true,
        release_action,
    }
}

pub(super) struct ReverseCopyCommit<'a> {
    pub(super) pool_key: u64,
    pub(super) client_buffer_id: ClientBufferId,
    pub(super) dmabuf: &'a Dmabuf,
    pub(super) sync_points: &'a SurfaceSyncPoints,
    pub(super) render_supports_dmabuf: bool,
}

pub(super) struct ReverseCopyOutput {
    pub(super) slot_index: usize,
    pub(super) staging_id: u64,
    pub(super) dmabuf_fd: OwnedFd,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) fourcc: u32,
    pub(super) modifier: u64,
    pub(super) row_pitch: u64,
    pub(super) offset: u64,
}

pub(super) struct ReverseCopyExecution {
    pub(super) output: ReverseCopyOutput,
    pub(super) r_acquire_handle: Option<AcquireSyncHandle>,
    pub(super) d_copy_wait_fd: Option<OwnedFd>,
    pub(super) client_release_sync_fd: Option<OwnedFd>,
    pub(super) evicted_staging_id: Option<u64>,
}

pub(super) struct ReverseCopyError {
    pub(super) error: GpuError,
    pub(super) submitted_release_sync_fd: Option<OwnedFd>,
    pub(super) evicted_staging_id: Option<u64>,
}

fn dmabuf_dimensions(dmabuf: &Dmabuf) -> Result<(u32, u32), GpuError> {
    let width = u32::try_from(dmabuf.size().w)
        .map_err(|_| GpuError::ScanoutTarget("invalid foreign buffer width".to_owned()))?;
    let height = u32::try_from(dmabuf.size().h)
        .map_err(|_| GpuError::ScanoutTarget("invalid foreign buffer height".to_owned()))?;
    Ok((width, height))
}

fn collect_dmabuf_planes<'a>(dmabuf: &'a Dmabuf) -> Vec<DmabufPlaneDesc<'a>> {
    dmabuf
        .handles()
        .zip(dmabuf.offsets())
        .zip(dmabuf.strides())
        .take(MAX_DMABUF_PLANES)
        .map(|((fd, offset), stride)| DmabufPlaneDesc { fd, offset, stride })
        .collect()
}

fn attach_reverse_copy_release_sync(
    pending_release_syncs: &mut PendingReleaseSyncQueue,
    sync_points: &SurfaceSyncPoints,
    client_release_sync_fd: Option<OwnedFd>,
) {
    let Some(release_point) = sync_points.release_point.as_ref() else {
        return;
    };
    let Some(rel_fd) = client_release_sync_fd else {
        let _ = release_point.signal();
        return;
    };
    if let Err(err) = pending_release_syncs.enqueue_release_sync_file(release_point.clone(), rel_fd)
    {
        debug!(
            error = %err,
            "failed to enqueue reverse-copy release sync_file; signaling directly"
        );
        let _ = release_point.signal();
    }
}

fn import_reverse_copy_acquire(
    explicit_sync: &mut ExplicitSyncPool,
    d_copy_done_sync_fd: Option<OwnedFd>,
) -> Result<(Option<AcquireSyncHandle>, Option<OwnedFd>), GpuError> {
    let Some(fd) = d_copy_done_sync_fd else {
        return Ok((None, None));
    };
    let wait_fd = smithay::reexports::rustix::io::fcntl_dupfd_cloexec(fd.as_fd(), 0).ok();
    let handle = explicit_sync.import_acquire_sync_fd(fd)?;
    Ok(((!handle.is_noop()).then_some(handle), wait_fd))
}

fn finish_reverse_copy_execution(
    explicit_sync: &mut ExplicitSyncPool,
    copied: kylver_gpu::ForeignCopyResult,
) -> Result<ReverseCopyExecution, ReverseCopyError> {
    // D already submitted the copy; return its release sync FD on acquire import failure
    // so the caller never signals the client buffer prematurely.
    let evicted_staging_id = copied.evicted_staging_id;
    let client_release_sync_fd = copied.client_release_sync_fd;
    let output = ReverseCopyOutput {
        slot_index: copied.slot_index,
        staging_id: copied.staging_id,
        dmabuf_fd: copied.dmabuf_fd,
        width: copied.width,
        height: copied.height,
        fourcc: copied.fourcc,
        modifier: copied.modifier,
        row_pitch: copied.row_pitch,
        offset: copied.offset,
    };
    let (r_acquire_handle, d_copy_wait_fd) =
        match import_reverse_copy_acquire(explicit_sync, copied.d_copy_done_sync_fd) {
            Ok(pair) => pair,
            Err(error) => {
                return Err(ReverseCopyError {
                    error,
                    submitted_release_sync_fd: client_release_sync_fd,
                    evicted_staging_id,
                });
            }
        };
    Ok(ReverseCopyExecution {
        output,
        r_acquire_handle,
        d_copy_wait_fd,
        client_release_sync_fd,
        evicted_staging_id,
    })
}

pub(super) fn execute_synced_reverse_copy(
    transfer_ctx: &mut VulkanTransferContext,
    explicit_sync: &mut ExplicitSyncPool,
    commit: ReverseCopyCommit<'_>,
) -> Result<ReverseCopyExecution, ReverseCopyError> {
    let pre_err = |error| ReverseCopyError {
        error,
        submitted_release_sync_fd: None,
        evicted_staging_id: None,
    };
    if !commit.render_supports_dmabuf {
        return Err(pre_err(GpuError::DmabufExport(
            "render GPU does not support DMA-BUF import for reverse copy".to_owned(),
        )));
    }
    let (width, height) = dmabuf_dimensions(commit.dmabuf).map_err(pre_err)?;
    let fmt = commit.dmabuf.format();
    let planes = collect_dmabuf_planes(commit.dmabuf);
    let desc = TransferDmabufDesc {
        width,
        height,
        fourcc: fmt.code as u32,
        modifier: u64::from(fmt.modifier),
        planes: &planes,
    };
    let client_acquire_sync_fd = commit
        .sync_points
        .export_acquire_sync_file()
        .map_err(|err| {
            pre_err(GpuError::SyncObj(format!(
                "export client acquire sync_file failed: {err}"
            )))
        })?;
    let copied = transfer_ctx
        .copy_foreign_client_to_linear(ForeignCopyRequest {
            pool_key: commit.pool_key,
            client_key: commit.client_buffer_id.0,
            client_desc: &desc,
            client_acquire_sync_fd,
        })
        .map_err(|err| ReverseCopyError {
            error: err.error,
            submitted_release_sync_fd: err.submitted_sync_fd,
            evicted_staging_id: err.evicted_staging_id,
        })?;
    finish_reverse_copy_execution(explicit_sync, copied)
}

struct ForeignWindowBuffer {
    pool_key: u64,
    wl_surface: WlSurface,
    buffer_id: ClientBufferId,
    commit_count: Option<u64>,
    dmabuf: Dmabuf,
}

fn read_surface_commit_count(surface: &WlSurface) -> Option<u64> {
    with_renderer_surface_state(surface, |rs| {
        rs.current_commit()
            .distance(Some(
                smithay::backend::renderer::utils::CommitCounter::default(),
            ))
            .and_then(|d| u64::try_from(d).ok())
    })
    .flatten()
}

fn find_foreign_window_buffers(
    rt: &mut DrmRuntime,
    slot: &DrmOutputSlot,
) -> Vec<ForeignWindowBuffer> {
    let render_sampleable = rt.state.render_sampleable_formats().to_vec();
    if render_sampleable.is_empty() {
        return Vec::new();
    }
    let logical_output = logical_output_for_slot(slot.output_id, slot.mirror_of);
    let window_ids: Vec<WindowId> = rt
        .state
        .core
        .windows_back_to_front_on_output(logical_output)
        .into_iter()
        .map(|w| w.id)
        .collect();
    let mut foreign = Vec::new();
    for win_id in window_ids {
        let Some(entry) = inspect_foreign_window(rt, slot, win_id, &render_sampleable) else {
            continue;
        };
        foreign.push(entry);
    }
    foreign
}

fn inspect_foreign_window(
    rt: &mut DrmRuntime,
    slot: &DrmOutputSlot,
    win_id: WindowId,
    render_sampleable: &[DmabufFormatPair],
) -> Option<ForeignWindowBuffer> {
    let wl_surface = rt.state.windows.get(&win_id)?.wl_surface()?;
    let (wl_buffer, _) = extract_committed_wayland_buffer(&wl_surface)?;
    let dmabuf = get_dmabuf(&wl_buffer).ok()?.clone();
    let fmt = dmabuf.format();
    if dmabuf_format_allowed_for_import(
        fmt.code as u32,
        u64::from(fmt.modifier),
        render_sampleable,
        &[],
    ) {
        return None;
    }
    let buffer_id = rt.state.client_buffer_id(&wl_buffer);
    let commit_count = read_surface_commit_count(&wl_surface);
    let last_copied = slot.cross_gpu.last_foreign_commits.get(&win_id.0).copied();
    let is_cached = rt.scene.dmabuf_cache.contains(buffer_id);
    if !should_run_foreign_reverse_copy(last_copied, buffer_id, commit_count, is_cached) {
        return None;
    }
    Some(ForeignWindowBuffer {
        pool_key: win_id.0,
        wl_surface,
        buffer_id,
        commit_count,
        dmabuf,
    })
}

fn import_linear_copy_into_scene(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    entry: &ForeignWindowBuffer,
    imported: (
        ReverseCopyOutput,
        Option<AcquireSyncHandle>,
        Option<OwnedFd>,
    ),
) -> bool {
    let (out, maybe_wait, wait_fd) = imported;
    let plane = [DmabufPlaneDesc {
        fd: out.dmabuf_fd.as_fd(),
        offset: u32::try_from(out.offset).unwrap_or(0),
        stride: u32::try_from(out.row_pitch).unwrap_or(0),
    }];
    let desc = ClientDmabufDesc {
        width: out.width,
        height: out.height,
        fourcc: out.fourcc,
        modifier: out.modifier,
        planes: &plane,
    };
    if let Err(err) = rt.scene.dmabuf_cache.bind_foreign_staging(
        rt.panel_host.context(),
        (entry.buffer_id, out.staging_id),
        &desc,
    ) {
        if let Some(wait) = maybe_wait {
            rt.explicit_sync.cancel_acquire(wait);
        }
        debug!(buffer_id = ?entry.buffer_id, error = %err, "failed to import reverse-copied linear DMA-BUF on R");
        return false;
    }
    if let Some(wait) = maybe_wait {
        slot.cross_gpu.pending_foreign_acquire_waits.push(wait);
    }
    if let Some(fd) = wait_fd {
        slot.cross_gpu.pending_foreign_copy_sync_fds.push(fd);
    }
    slot.cross_gpu
        .pending_foreign_r_done_targets
        .push((entry.pool_key, out.slot_index));
    slot.cross_gpu
        .last_foreign_commits
        .insert(entry.pool_key, (entry.buffer_id, entry.commit_count));
    true
}

fn revoke_and_log_late_foreign(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    entry: &ForeignWindowBuffer,
) {
    if record_late_foreign_buffer_log(
        &mut slot.cross_gpu.logged_late_foreign_buffers,
        entry.buffer_id,
    ) {
        warn!(
            buffer_id = ?entry.buffer_id,
            "late foreign DMA-BUF could not be imported on R; revoking Tranche 0 while preserving submitted release sync"
        );
    }
    rt.surface_feedback_cache.remove(&entry.wl_surface.id());
    revoke_surface_dmabuf_feedback(&entry.wl_surface, rt.state.default_dmabuf_feedback());
}

fn evict_replaced_foreign_staging(rt: &mut DrmRuntime, evicted_staging_id: Option<u64>) {
    if let Some(old_id) = evicted_staging_id {
        let _ = rt.scene.dmabuf_cache.evict_foreign_staging(&[old_id]);
    }
}

fn resolve_foreign_outcome(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    entry: &ForeignWindowBuffer,
    outcome: Option<Result<ReverseCopyExecution, ReverseCopyError>>,
) -> (bool, bool, Option<OwnedFd>) {
    match outcome {
        Some(Ok(exec)) => {
            evict_replaced_foreign_staging(rt, exec.evicted_staging_id);
            let ok = import_linear_copy_into_scene(
                rt,
                slot,
                entry,
                (exec.output, exec.r_acquire_handle, exec.d_copy_wait_fd),
            );
            (true, ok, exec.client_release_sync_fd)
        }
        Some(Err(ReverseCopyError {
            error,
            submitted_release_sync_fd: Some(rel_fd),
            evicted_staging_id,
        })) => {
            evict_replaced_foreign_staging(rt, evicted_staging_id);
            debug!(buffer_id = ?entry.buffer_id, error = %error, "reverse D->R copy failed after submit; preserving release fence");
            (true, false, Some(rel_fd))
        }
        Some(Err(ReverseCopyError {
            error,
            submitted_release_sync_fd: None,
            evicted_staging_id,
        })) => {
            evict_replaced_foreign_staging(rt, evicted_staging_id);
            debug!(buffer_id = ?entry.buffer_id, error = %error, "reverse D->R copy failed before submit; retaining last good buffer");
            (false, false, None)
        }
        None => (false, false, None),
    }
}

fn finalize_foreign_surface_result(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    (entry, sync_points): (&ForeignWindowBuffer, &SurfaceSyncPoints),
    outcome: Option<Result<ReverseCopyExecution, ReverseCopyError>>,
) {
    let (copy_submitted, import_ok, release_fd) = resolve_foreign_outcome(rt, slot, entry, outcome);
    let plan = plan_reverse_copy_finalization(copy_submitted, import_ok);
    match (plan.revoke_feedback, plan.release_action) {
        (true, ReverseCopyReleaseAction::SignalImmediately) => {
            rt.surface_feedback_cache.remove(&entry.wl_surface.id());
            let _ = handle_late_foreign_buffer(
                LateForeignBufferContext {
                    surface: &entry.wl_surface,
                    buffer_id: entry.buffer_id,
                    default_feedback: rt.state.default_dmabuf_feedback(),
                    sync_points,
                },
                &mut slot.cross_gpu.logged_late_foreign_buffers,
            );
        }
        (true, ReverseCopyReleaseAction::AttachSubmittedSyncFd) => {
            revoke_and_log_late_foreign(rt, slot, entry);
            attach_reverse_copy_release_sync(
                &mut rt.pending_release_syncs,
                sync_points,
                release_fd,
            );
        }
        (false, ReverseCopyReleaseAction::AttachSubmittedSyncFd) => {
            attach_reverse_copy_release_sync(
                &mut rt.pending_release_syncs,
                sync_points,
                release_fd,
            );
        }
        (false, ReverseCopyReleaseAction::SignalImmediately) => {
            let _ = sync_points.signal_release();
        }
    }
}

fn process_foreign_surface(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    entry: &ForeignWindowBuffer,
    render_supports_dmabuf: bool,
) {
    let sync_points = take_surface_sync_points(&entry.wl_surface);
    let outcome = (slot.gpu_node != rt.primary_node)
        .then(|| {
            rt.gpus
                .get_mut(&slot.gpu_node)
                .and_then(DrmGpuSlot::active_mut)
                .and_then(|g| g.transfer_ctx.as_mut())
                .filter(|t| !t.is_device_lost())
        })
        .flatten()
        .map(|tctx| {
            execute_synced_reverse_copy(
                tctx,
                &mut rt.explicit_sync,
                ReverseCopyCommit {
                    pool_key: entry.pool_key,
                    client_buffer_id: entry.buffer_id,
                    dmabuf: &entry.dmabuf,
                    sync_points: &sync_points,
                    render_supports_dmabuf,
                },
            )
        });
    finalize_foreign_surface_result(rt, slot, (entry, &sync_points), outcome);
}

pub(super) fn prepare_foreign_surfaces_for_slot(rt: &mut DrmRuntime, slot: &mut DrmOutputSlot) {
    if slot.mirror_of.is_some() {
        return;
    }
    let foreign = find_foreign_window_buffers(rt, slot);
    if foreign.is_empty() {
        return;
    }
    let render_supports_dmabuf = rt.panel_host.context().supports_dmabuf_export()
        && !rt
            .panel_host
            .context()
            .capabilities()
            .is_software_rasterizer;
    for entry in &foreign {
        process_foreign_surface(rt, slot, entry, render_supports_dmabuf);
    }
}

pub(super) fn flush_pending_foreign_r_done(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    r_done_fd: Option<&OwnedFd>,
) {
    let targets = std::mem::take(&mut slot.cross_gpu.pending_foreign_r_done_targets);
    if targets.is_empty() {
        return;
    }
    let Some(tctx) = rt
        .gpus
        .get_mut(&slot.gpu_node)
        .and_then(DrmGpuSlot::active_mut)
        .and_then(|g| g.transfer_ctx.as_mut())
    else {
        return;
    };
    for (pool_key, slot_index) in targets {
        let dup_fd = r_done_fd
            .and_then(|fd| smithay::reexports::rustix::io::fcntl_dupfd_cloexec(fd.as_fd(), 0).ok());
        tctx.store_foreign_copy_r_done_sync_fd(pool_key, slot_index, dup_fd);
    }
}
