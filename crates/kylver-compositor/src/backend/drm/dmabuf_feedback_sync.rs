// SPDX-License-Identifier: MIT

use std::{collections::HashSet, os::fd::AsFd, os::fd::OwnedFd};

use kylver_core::{
    DmabufFormatPair, OutputId, SurfaceFeedbackInput, SurfaceOverlayState,
    plan_surface_dmabuf_feedback,
};
use kylver_gpu::{
    AcquireSyncHandle, ClientBufferId, ClientDmabufDesc, DmabufPlaneDesc, ExplicitSyncPool,
    ForeignCopyRequest, GpuError, MAX_DMABUF_PLANES, ScanoutFormatModifier, TransferDmabufDesc,
    VulkanTransferContext,
};
use kylver_protocol::wayland::server::kylver_shell_manager_v1::PanelRole;
use smithay::{
    backend::allocator::{Buffer as _, dmabuf::Dmabuf},
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    wayland::dmabuf::{DmabufFeedback, get_dmabuf},
};
use tracing::{debug, warn};

use super::{
    formats::extract_committed_wayland_buffer,
    gpu_state::DrmGpuSlot,
    runtime::{DrmOutputSlot, DrmRuntime},
    scanout_eval::panel_belongs_to_output_drm,
};
use crate::{
    state::KylverState,
    syncobj::{
        PendingReleaseSyncQueue, SurfaceSyncPoints, apply_surface_feedback_plan,
        dmabuf_format_allowed_for_import, is_output_captured_for_feedback,
        revoke_surface_dmabuf_feedback, scanout_formats_to_pairs, take_surface_sync_points,
    },
};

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

fn classify_panel_overlay(role: PanelRole, opacity_u8: u8) -> (bool, bool) {
    let is_sustained_modal = role == PanelRole::Modal && opacity_u8 >= 200;
    let is_transient = matches!(role, PanelRole::Hud | PanelRole::Notification);
    (is_sustained_modal, is_transient)
}

pub(super) fn classify_output_overlay_state(
    state: &KylverState,
    output_id: OutputId,
    has_promoted_overlays: bool,
) -> SurfaceOverlayState {
    let mut has_transient = false;
    let panels = state
        .shell
        .visible_panels_front_to_back()
        .into_iter()
        .filter(|p| p.visible && panel_belongs_to_output_drm(p, state, output_id));
    for panel in panels {
        let (is_modal, is_transient) =
            classify_panel_overlay(panel.role, panel.last_glass.opacity_u8);
        if is_modal {
            return SurfaceOverlayState::SustainedOpaqueModal;
        }
        has_transient |= is_transient;
    }
    if !has_transient {
        SurfaceOverlayState::None
    } else if has_promoted_overlays {
        SurfaceOverlayState::PromotedToHardwarePlane
    } else {
        SurfaceOverlayState::TransientUnpromoted
    }
}

fn append_unique_formats(
    dst: &mut Vec<ScanoutFormatModifier>,
    seen: &mut HashSet<ScanoutFormatModifier>,
    formats: &[ScanoutFormatModifier],
) {
    for &fmt in formats {
        if seen.insert(fmt) {
            dst.push(fmt);
        }
    }
}

pub(super) fn sync_allowed_secondary_scanout_formats(rt: &mut DrmRuntime) {
    let primary_node = rt.primary_node;
    let mut allowed = Vec::new();
    let mut seen = HashSet::new();
    let active_secondary_slots = rt
        .outputs
        .values()
        .filter(|s| s.gpu_node != primary_node && rt.gpu_active(s.gpu_node).is_some());
    for slot in active_secondary_slots {
        append_unique_formats(&mut allowed, &mut seen, &slot.primary_plane_formats);
    }
    rt.state.set_allowed_secondary_scanout_formats(allowed);
}

fn is_structural_transition(rt: &DrmRuntime) -> bool {
    rt.state.core.is_locked()
        || rt.state.core.is_overview_active()
        || rt.state.reconciler.is_workspace_sliding()
        || rt.state.core.active_grab().is_some()
        || rt.scene.has_active_crossfades()
}

pub(super) fn sync_surface_feedback_for_slot(
    rt: &DrmRuntime,
    slot: &DrmOutputSlot,
    default_fourccs: &[u32],
) {
    let render_device = rt.render_node.dev_id();
    let output_device = rt
        .gpu_meta(slot.gpu_node)
        .filter(|_| rt.gpu_active(slot.gpu_node).is_some())
        .map_or(render_device, |m| m.render_node.dev_id());
    let has_shader_override = (!slot.hdr_enabled && slot.has_ctm_color_override)
        || slot.output_hdr_shader_override_active(&rt.state);
    let has_active_capture = is_output_captured_for_feedback(&rt.state, slot.output_id);
    let in_structural_transition = is_structural_transition(rt);
    let overlay_state = classify_output_overlay_state(
        &rt.state,
        slot.output_id,
        !slot.active_overlay_planes.is_empty(),
    );
    let output_primary_pairs: Vec<DmabufFormatPair> =
        scanout_formats_to_pairs(&slot.primary_plane_formats);
    let render_sampleable = rt.state.render_sampleable_formats();

    for win in rt
        .state
        .core
        .windows_back_to_front_on_output(slot.output_id)
    {
        let Some(wl_surface) = rt.state.windows.get(&win.id).and_then(|w| w.wl_surface()) else {
            continue;
        };
        let plan = plan_surface_dmabuf_feedback(&SurfaceFeedbackInput {
            render_device,
            output_device,
            is_fullscreen: win.fullscreen,
            has_shader_override,
            has_active_capture_or_recording: has_active_capture,
            in_structural_transition,
            overlay_state,
            render_sampleable_formats: render_sampleable,
            output_primary_plane_formats: &output_primary_pairs,
            default_feedback_fourccs: default_fourccs,
        });
        let _ = apply_surface_feedback_plan(&wl_surface, &plan);
    }
}

pub(super) fn sync_all_per_surface_dmabuf_feedback(rt: &DrmRuntime) {
    if rt.state.render_sampleable_formats().is_empty() {
        return;
    }
    let default_fourccs: Vec<u32> = rt.state.default_dmabuf_fourccs().iter().copied().collect();
    for slot in rt.outputs.values().filter(|s| s.is_active()) {
        sync_surface_feedback_for_slot(rt, slot, &default_fourccs);
    }
}

fn revoke_output_surfaces(rt: &DrmRuntime, output_id: OutputId, default_feedback: &DmabufFeedback) {
    let surfaces = rt
        .state
        .core
        .windows_back_to_front_on_output(output_id)
        .into_iter()
        .filter_map(|win| rt.state.windows.get(&win.id).and_then(|w| w.wl_surface()));
    for wl_surface in surfaces {
        revoke_surface_dmabuf_feedback(&wl_surface, Some(default_feedback));
    }
}

pub(super) fn revoke_all_surface_feedback_for_gpu(
    rt: &DrmRuntime,
    gpu_node: smithay::backend::drm::DrmNode,
) {
    let Some(default_feedback) = rt.state.default_dmabuf_feedback() else {
        return;
    };
    for slot in rt.outputs.values().filter(|s| s.gpu_node == gpu_node) {
        revoke_output_surfaces(rt, slot.output_id, default_feedback);
    }
}

pub(super) fn handle_late_foreign_buffer(
    ctx: LateForeignBufferContext<'_>,
    logged_buffers: &mut HashSet<ClientBufferId>,
) -> LateForeignBufferOutcome {
    let logged_warning = logged_buffers.insert(ctx.buffer_id);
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

pub(super) struct ReverseCopyCommit<'a> {
    pub(super) pool_key: u64,
    pub(super) client_buffer_id: ClientBufferId,
    pub(super) dmabuf: &'a Dmabuf,
    pub(super) sync_points: &'a SurfaceSyncPoints,
    pub(super) render_supports_dmabuf: bool,
}

pub(super) struct ReverseCopyOutput {
    pub(super) dmabuf_fd: OwnedFd,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) fourcc: u32,
    pub(super) modifier: u64,
    pub(super) row_pitch: u64,
    pub(super) offset: u64,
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

pub(super) fn execute_synced_reverse_copy(
    transfer_ctx: &mut VulkanTransferContext,
    explicit_sync: &mut ExplicitSyncPool,
    pending_release_syncs: &mut PendingReleaseSyncQueue,
    commit: ReverseCopyCommit<'_>,
) -> Result<(ReverseCopyOutput, Option<AcquireSyncHandle>), GpuError> {
    if !commit.render_supports_dmabuf {
        return Err(GpuError::DmabufExport(
            "render GPU does not support DMA-BUF import for reverse copy".to_owned(),
        ));
    }
    let (width, height) = dmabuf_dimensions(commit.dmabuf)?;
    let fmt = commit.dmabuf.format();
    let planes = collect_dmabuf_planes(commit.dmabuf);
    let desc = TransferDmabufDesc {
        width,
        height,
        fourcc: fmt.code as u32,
        modifier: u64::from(fmt.modifier),
        planes: &planes,
    };

    // Export client_acquire_sync_fd exactly once per commit (never double-waited by D and R).
    let client_acquire_sync_fd = commit
        .sync_points
        .export_acquire_sync_file()
        .map_err(|err| {
            GpuError::SyncObj(format!("export client acquire sync_file failed: {err}"))
        })?;
    let copied = transfer_ctx.copy_foreign_client_to_linear(ForeignCopyRequest {
        pool_key: commit.pool_key,
        client_key: commit.client_buffer_id.0,
        client_desc: &desc,
        client_acquire_sync_fd,
    })?;
    let r_acquire_handle = match copied.d_copy_done_sync_fd {
        Some(fd) => {
            let handle = explicit_sync.import_acquire_sync_fd(fd)?;
            (!handle.is_noop()).then_some(handle)
        }
        None => None,
    };
    attach_reverse_copy_release_sync(
        pending_release_syncs,
        commit.sync_points,
        copied.client_release_sync_fd,
    );
    Ok((
        ReverseCopyOutput {
            dmabuf_fd: copied.dmabuf_fd,
            width: copied.width,
            height: copied.height,
            fourcc: copied.fourcc,
            modifier: copied.modifier,
            row_pitch: copied.row_pitch,
            offset: copied.offset,
        },
        r_acquire_handle,
    ))
}

struct ForeignWindowBuffer {
    pool_key: u64,
    wl_surface: WlSurface,
    buffer_id: ClientBufferId,
    dmabuf: Dmabuf,
}

fn find_foreign_window_buffers(
    rt: &mut DrmRuntime,
    output_id: OutputId,
) -> Vec<ForeignWindowBuffer> {
    let render_sampleable = rt.state.render_sampleable_formats().to_vec();
    if render_sampleable.is_empty() {
        return Vec::new();
    }
    let window_ids: Vec<_> = rt
        .state
        .core
        .windows_back_to_front_on_output(output_id)
        .into_iter()
        .map(|w| w.id)
        .collect();
    let mut foreign = Vec::new();
    for win_id in window_ids {
        let Some(entry) = inspect_foreign_window(rt, win_id, &render_sampleable) else {
            continue;
        };
        foreign.push(entry);
    }
    foreign
}

fn inspect_foreign_window(
    rt: &mut DrmRuntime,
    win_id: kylver_core::WindowId,
    render_sampleable: &[DmabufFormatPair],
) -> Option<ForeignWindowBuffer> {
    let wl_surface = rt.state.windows.get(&win_id)?.wl_surface()?;
    let (wl_buffer, _) = extract_committed_wayland_buffer(&wl_surface)?;
    let dmabuf = get_dmabuf(&wl_buffer).ok()?.clone();
    let buffer_id = rt.state.client_buffer_id(&wl_buffer);
    if rt.scene.dmabuf_cache.contains(buffer_id) {
        return None;
    }
    let fmt = dmabuf.format();
    if dmabuf_format_allowed_for_import(
        fmt.code as u32,
        u64::from(fmt.modifier),
        render_sampleable,
        &[],
    ) {
        return None;
    }
    Some(ForeignWindowBuffer {
        pool_key: win_id.0,
        wl_surface,
        buffer_id,
        dmabuf,
    })
}

fn import_linear_copy_into_scene(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    entry: &ForeignWindowBuffer,
    copied: (ReverseCopyOutput, Option<AcquireSyncHandle>),
) -> bool {
    let (out, maybe_wait) = copied;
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
    if let Err(err) =
        rt.scene
            .dmabuf_cache
            .get_or_import(rt.panel_host.context(), entry.buffer_id, &desc)
    {
        if let Some(wait) = maybe_wait {
            rt.explicit_sync.cancel_acquire(wait);
        }
        debug!(buffer_id = ?entry.buffer_id, error = %err, "failed to import reverse-copied linear DMA-BUF on R");
        return false;
    }
    if let Some(wait) = maybe_wait {
        slot.cross_gpu.pending_foreign_acquire_waits.push(wait);
    }
    true
}

fn retain_late_foreign(
    rt: &DrmRuntime,
    slot: &mut DrmOutputSlot,
    entry: &ForeignWindowBuffer,
    sync_points: &SurfaceSyncPoints,
) {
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

fn process_foreign_surface(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    entry: &ForeignWindowBuffer,
    render_supports_dmabuf: bool,
) {
    let sync_points = take_surface_sync_points(&entry.wl_surface);
    let copied = (slot.gpu_node != rt.primary_node)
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
                &mut rt.pending_release_syncs,
                ReverseCopyCommit {
                    pool_key: entry.pool_key,
                    client_buffer_id: entry.buffer_id,
                    dmabuf: &entry.dmabuf,
                    sync_points: &sync_points,
                    render_supports_dmabuf,
                },
            )
        });
    match copied {
        Some(Ok(result)) => {
            if !import_linear_copy_into_scene(rt, slot, entry, result) {
                retain_late_foreign(rt, slot, entry, &sync_points);
            }
        }
        Some(Err(err)) => {
            debug!(buffer_id = ?entry.buffer_id, error = %err, "reverse D->R copy failed; retaining last good buffer");
            retain_late_foreign(rt, slot, entry, &sync_points);
        }
        None => retain_late_foreign(rt, slot, entry, &sync_points),
    }
}

pub(super) fn prepare_foreign_surfaces_for_slot(rt: &mut DrmRuntime, slot: &mut DrmOutputSlot) {
    let foreign = find_foreign_window_buffers(rt, slot.output_id);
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
