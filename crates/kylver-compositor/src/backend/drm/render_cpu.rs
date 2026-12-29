// SPDX-License-Identifier: MIT

use kylver_gpu::wgpu;
use std::{sync::Arc, time::Instant};

use kylver_gpu::{
    AcquireSyncHandle, DRM_FORMAT_XRGB8888, GpuError, OutputTransform,
    copy_packed_pixels_to_strided,
};
use smithay::reexports::drm::{
    buffer::Buffer as DrmBuffer,
    control::{Device as ControlDevice, framebuffer},
};
use tracing::{debug, warn};

use super::{
    DRM_EBUSY_RETRY_DELAY,
    buffers::CpuDumbSlot,
    cursor_plan::{is_drm_error_busy, is_drm_error_inactive},
    explicit_sync::{
        attach_composited_release_syncs, collect_composited_explicit_sync_points_for_output,
        prepare_composited_acquire_waits, signal_all_client_releases,
    },
    hdr::commit::{
        UnifiedModesetCommitParams, UnifiedModesetError, UnifiedModesetFailureAction,
        handle_unified_modeset_failure, submit_unified_modeset_commit,
    },
    planes::{CompositedPlanesSpec, queue_composited_planes},
    render::CompositedRenderContext,
    render_composited::{
        build_slot_render_target_spec, slot_capture_work_flags, slot_include_software_cursor,
    },
    runtime::{
        DrmOutputSlot, DrmRuntime, PresentedBuffer, PresentedFrame,
        has_calibration_shader_override, slot_frame_interval,
    },
    transforms::resolve_plane_transform_for_buffer,
};
use crate::{
    backend::scene::{
        StageBExplicitSyncBatch, StageBExplicitSyncOutcome, StageBRenderOptions,
        StageBScanoutSubmission,
    },
    presentation::PendingPresentationFeedbacks,
    syncobj::SurfaceSyncPoints,
};

pub(super) fn render_composited_cpu_fallback_frame_for_slot(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    ctx: CompositedRenderContext,
) -> Result<bool, GpuError> {
    let output_u32 = slot.physical_size_u32();
    let (slot_index, dumb_slot, fb_handle) = prepare_cpu_dumb_and_target(rt, slot, output_u32)?;

    let scene_output_id = slot.mirror_of.unwrap_or(slot.output_id);
    let client_syncs = collect_composited_explicit_sync_points_for_output(
        &rt.state,
        scene_output_id,
        ctx.pointer_on_this_output,
    );
    let acquire_waits = prepare_cpu_acquire_waits(rt, &client_syncs)?;
    let include_cursor = !rt
        .state
        .hdr_store
        .calibration()
        .has_active_patch(slot.output_id)
        && slot_include_software_cursor(slot, ctx.pointer_on_this_output);

    render_scene_into_cpu_target(
        rt,
        slot,
        (&ctx, output_u32, include_cursor),
        (acquire_waits, &client_syncs),
    )?;
    let ran_capture = run_cpu_fallback_captures(rt, slot, output_u32, include_cursor);
    let xrgb_pixels = readback_cpu_target_pixels(rt, slot, &client_syncs)?;

    // Readback waited for GPU completion; bridge or signal client release timeline points cleanly.
    attach_composited_release_syncs(
        rt.panel_host.context(),
        &mut rt.explicit_sync,
        &mut rt.pending_release_syncs,
        client_syncs,
    )?;

    let gpu_drm_fd = rt
        .gpu_active(slot.gpu_node)
        .map(|gpu| gpu.drm_fd.clone())
        .ok_or_else(|| GpuError::ScanoutTarget("owning DRM GPU is no longer active".to_owned()))?;
    copy_xrgb_pixels_into_dumb_slot(&gpu_drm_fd, &dumb_slot, output_u32, &xrgb_pixels)?;
    submit_cpu_fallback_to_kms(
        rt,
        slot,
        ctx,
        (slot_index, dumb_slot, fb_handle, output_u32),
    )
    .map(|()| ran_capture)
}

fn prepare_cpu_dumb_and_target(
    rt: &DrmRuntime,
    slot: &mut DrmOutputSlot,
    output_u32: (u32, u32),
) -> Result<(usize, Arc<CpuDumbSlot>, framebuffer::Handle), GpuError> {
    let gpu = rt
        .gpu_active(slot.gpu_node)
        .ok_or_else(|| GpuError::ScanoutTarget("owning DRM GPU is no longer active".to_owned()))?;
    slot.cpu_dumb_ring
        .ensure_allocated(&gpu.drm_fd, output_u32)
        .map_err(|err| GpuError::ScanoutTarget(err.to_string()))?;

    let busy_a = slot
        .current_frame
        .as_ref()
        .and_then(PresentedFrame::dumb_slot_index);
    let busy_b = slot
        .pending_frame
        .as_ref()
        .and_then(PresentedFrame::dumb_slot_index);
    let (slot_index, dumb_slot) = slot
        .cpu_dumb_ring
        .acquire_free_slot(busy_a, busy_b)
        .ok_or_else(|| {
            GpuError::ScanoutTarget("all CPU fallback KMS dumb buffer slots are busy".to_owned())
        })?;
    let fb_handle = dumb_slot.fb;

    let _ = slot.cpu_fallback.ensure_target(
        rt.panel_host.context(),
        output_u32.0,
        output_u32.1,
        wgpu::TextureFormat::Bgra8Unorm,
    )?;
    if slot.cpu_fallback.target_texture().is_none() || slot.cpu_fallback.target_view().is_none() {
        return Err(GpuError::ScanoutTarget(
            "CPU fallback render target missing after ensure_target".to_owned(),
        ));
    }
    Ok((slot_index, dumb_slot, fb_handle))
}

fn prepare_cpu_acquire_waits(
    rt: &mut DrmRuntime,
    client_syncs: &[SurfaceSyncPoints],
) -> Result<Vec<AcquireSyncHandle>, GpuError> {
    match prepare_composited_acquire_waits(&mut rt.explicit_sync, client_syncs) {
        Ok(waits) => Ok(waits),
        Err(GpuError::DeviceLost) => {
            signal_all_client_releases(client_syncs);
            Err(GpuError::DeviceLost)
        }
        Err(err) => {
            warn!(
                error = %err,
                "failed to import CPU-fallback explicit-sync acquire waits; continuing frame"
            );
            Ok(Vec::new())
        }
    }
}

fn render_scene_into_cpu_target(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    params: (&CompositedRenderContext, (u32, u32), bool),
    sync: (Vec<AcquireSyncHandle>, &[SurfaceSyncPoints]),
) -> Result<(), GpuError> {
    let (ctx, output_u32, include_cursor) = params;
    let (acquire_waits, client_syncs) = sync;
    let target_tex = slot.cpu_fallback.target_texture().ok_or_else(|| {
        GpuError::ScanoutTarget("CPU fallback render target texture missing".to_owned())
    })?;
    let target_view = slot.cpu_fallback.target_view().ok_or_else(|| {
        GpuError::ScanoutTarget("CPU fallback render target view missing".to_owned())
    })?;
    let target_spec = build_slot_render_target_spec(slot, ctx.logical_rect, output_u32);
    let mut sync_outcome = StageBExplicitSyncOutcome::NotSignaled;

    std::mem::swap(&mut rt.scene.backdrop_blur, &mut slot.backdrop_blur);
    let render_res = rt.scene.render_output_frame_into_view_with_scanout(
        &mut rt.state,
        &mut rt.panel_host,
        target_view,
        Some(target_tex),
        wgpu::TextureFormat::Bgra8Unorm,
        target_spec,
        StageBRenderOptions {
            include_cursor,
            exclude_capture_ui: false,
            only_window: None,
            target_source_key: None,
        },
        StageBScanoutSubmission {
            contents: Some(&mut slot.rendered),
            acquire_slot: None,
            release_slot: None,
            explicit_sync: Some(StageBExplicitSyncBatch {
                pool: &mut rt.explicit_sync,
                waits: acquire_waits,
                signal: None,
                outcome: &mut sync_outcome,
            }),
            damage: None,
        },
    );
    std::mem::swap(&mut rt.scene.backdrop_blur, &mut slot.backdrop_blur);

    if let Err(err) = render_res {
        wait_if_not_device_lost(rt, &err);
        signal_all_client_releases(client_syncs);
        return Err(err);
    }
    Ok(())
}

fn run_cpu_fallback_captures(
    rt: &mut DrmRuntime,
    slot: &DrmOutputSlot,
    output_u32: (u32, u32),
    include_cursor: bool,
) -> bool {
    let (is_primary_capture_slot, had_capture_work) = slot_capture_work_flags(rt, slot);
    if !had_capture_work {
        return false;
    }
    let Some(target_tex) = slot.cpu_fallback.target_texture() else {
        return false;
    };
    let sdr_has_cal_override = !slot.hdr_enabled
        && has_calibration_shader_override(&rt.state, slot.output_id, slot.hdr_enabled);
    let rendered_target = (!sdr_has_cal_override).then_some((
        target_tex,
        wgpu::TextureFormat::Bgra8Unorm,
        output_u32,
    ));
    rt.state.process_wgpu_captures_nonblocking_for_output(
        &mut rt.scene,
        &mut rt.panel_host,
        Some(slot.output_id),
        rendered_target,
        include_cursor,
        is_primary_capture_slot,
        crate::image_capture::AsyncCaptureContext {
            explicit_sync: Some(&mut rt.explicit_sync),
            source_surface: None,
            source_pin: None,
            pinned_slots: Some(&mut rt.pinned_slots),
            skip_outputs: None,
        },
    );
    super::event_loop::register_pending_async_capture_sources(rt);
    true
}

fn readback_cpu_target_pixels(
    rt: &DrmRuntime,
    slot: &mut DrmOutputSlot,
    client_syncs: &[SurfaceSyncPoints],
) -> Result<Vec<u8>, GpuError> {
    match slot
        .cpu_fallback
        .readback_for_fourcc(rt.panel_host.context(), DRM_FORMAT_XRGB8888)
    {
        Ok(pixels) => Ok(pixels),
        Err(err) => {
            wait_if_not_device_lost(rt, &err);
            signal_all_client_releases(client_syncs);
            Err(err)
        }
    }
}

fn wait_if_not_device_lost(rt: &DrmRuntime, err: &GpuError) {
    if !matches!(err, GpuError::DeviceLost) {
        let _ = rt.panel_host.context().device().poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        });
    }
}

fn copy_xrgb_pixels_into_dumb_slot(
    drm_fd: &smithay::backend::drm::DrmDeviceFd,
    dumb_slot: &Arc<CpuDumbSlot>,
    output_u32: (u32, u32),
    xrgb_pixels: &[u8],
) -> Result<(), GpuError> {
    let (out_w, out_h) = output_u32;
    let mut buffer_guard = dumb_slot.buffer.lock().map_err(|_| {
        GpuError::ScanoutTarget("CPU fallback dumb buffer mutex poisoned".to_owned())
    })?;
    let pitch = buffer_guard.pitch();
    let mut mapping = drm_fd
        .map_dumb_buffer(&mut buffer_guard)
        .map_err(|err| GpuError::ScanoutTarget(format!("map_dumb_buffer failed: {err}")))?;
    copy_packed_pixels_to_strided(xrgb_pixels, out_w, out_h, &mut mapping, pitch)?;
    Ok(())
}

fn submit_cpu_fallback_to_kms(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    ctx: CompositedRenderContext,
    target: (usize, Arc<CpuDumbSlot>, framebuffer::Handle, (u32, u32)),
) -> Result<(), GpuError> {
    let (slot_index, dumb_slot, fb_handle, output_u32) = target;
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
        let outcome = match submit_unified_modeset_commit(
            rt,
            slot,
            UnifiedModesetCommitParams {
                fb: fb_handle,
                output_size: output_u32,
                primary_transform: primary_plan.kms_transform,
            },
        ) {
            Ok(outcome) => outcome,
            Err(UnifiedModesetError::Detached) => {
                // Escape hatch left `slot.drm_surface = None`; `render_drm_output_frame` will run
                // full detached-slot teardown without a redundant HDR->SDR revert.
                return Ok(());
            }
            Err(UnifiedModesetError::Busy) => {
                debug!(
                    connector = %slot.name,
                    "DRM CPU-fallback modeset commit returned EBUSY; keeping output dirty"
                );
                slot.busy_retry_at = Some(Instant::now() + DRM_EBUSY_RETRY_DELAY);
                slot.needs_redraw = true;
                return Ok(());
            }
            Err(UnifiedModesetError::Inactive) => {
                debug!(
                    connector = %slot.name,
                    "DRM CPU-fallback modeset commit skipped because device is inactive"
                );
                return Ok(());
            }
            Err(UnifiedModesetError::Failed(msg)) => {
                return match handle_unified_modeset_failure(rt, slot, Instant::now()) {
                    UnifiedModesetFailureAction::Inactive
                    | UnifiedModesetFailureAction::RevertHdrToSdr => Ok(()),
                    UnifiedModesetFailureAction::RetryLater => Err(GpuError::ScanoutTarget(msg)),
                };
            }
        };
        record_cpu_fallback_submitted(
            rt,
            slot,
            ctx,
            (slot_index, dumb_slot, feedbacks, outcome.cursor_failed),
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
        return Ok(());
    }

    let Some(surface) = slot.drm_surface.as_ref() else {
        return Err(GpuError::ScanoutTarget(
            "DrmSurface missing during CPU fallback submit".to_owned(),
        ));
    };
    let cursor_failed = match queue_composited_planes(
        surface,
        &mut slot.vrr,
        &mut slot.hw_cursor,
        CompositedPlanesSpec {
            connector_name: &slot.name,
            desired_vrr: ctx.desired_vrr,
            output_size: output_u32,
            primary_fb: fb_handle,
            primary_transform: primary_plan.kms_transform,
            primary_fence: None,
            primary_damage_clips: None,
            previously_active_overlays: &slot.active_overlay_planes,
            first_frame: slot.first_frame,
        },
    ) {
        Ok(failed) => failed,
        Err(err) if is_drm_error_busy(&err) => {
            debug!(
                connector = %slot.name,
                "DRM CPU-fallback commit returned EBUSY; keeping output dirty for short backoff retry"
            );
            slot.busy_retry_at = Some(Instant::now() + DRM_EBUSY_RETRY_DELAY);
            slot.needs_redraw = true;
            return Ok(());
        }
        Err(err) if is_drm_error_inactive(&err) => {
            debug!(
                connector = %slot.name,
                "DRM CPU-fallback commit skipped escalation because device is inactive"
            );
            return Ok(());
        }
        Err(err) => {
            slot.escalate_modeset_after_kms_error(rt.session_active, false, Instant::now());
            return Err(GpuError::ScanoutTarget(format!(
                "DRM commit/page_flip failed for CPU fallback: {err}"
            )));
        }
    };

    record_cpu_fallback_submitted(
        rt,
        slot,
        ctx,
        (slot_index, dumb_slot, feedbacks, cursor_failed),
    );
    Ok(())
}

fn record_cpu_fallback_submitted(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    ctx: CompositedRenderContext,
    submitted: (usize, Arc<CpuDumbSlot>, PendingPresentationFeedbacks, bool),
) {
    let (slot_index, dumb_slot, feedbacks, cursor_failed) = submitted;
    slot.primary_plane_has_damage_clips = false;
    slot.damage_tracker.invalidate_full();
    slot.active_overlay_planes.clear();
    let receipts = slot.take_receipts(rt);
    let rendered = std::mem::take(&mut slot.rendered);
    super::runtime::replace_slot_pending_frame(
        slot,
        PresentedFrame::composited(
            PresentedBuffer::CompositedDumb {
                slot_index,
                _slot: dumb_slot,
            },
            feedbacks,
            rendered,
            receipts,
            None,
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
    slot.needs_redraw = cursor_failed;
    rt.wgpu_maintenance.mark_dirty();
}
