// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_core::{OutputId, Rect};
use kylver_gpu::{
    ClientBufferId, DirectScanoutFallbackReason, ExplicitSyncPool, GpuError,
    MultiPlaneScanoutDecision, OutputScanoutCaps, ReclaimReport, SceneTextureKey,
};
use tracing::{debug, info, warn};

use super::{
    DRM_EBUSY_RETRY_DELAY,
    cursor_sync::sync_all_hw_cursors,
    direct_scanout::{DirectScanoutRequest, try_direct_scanout_frame_for_slot},
    frame_callbacks::pointer_belongs_to_output,
    hdr::{HDR_MODESET_RETRY_BACKOFF, commit::revert_slot_hdr_to_sdr_fail_closed},
    outputs_reconcile::{reconcile_drm_outputs, teardown_detached_slot_after_escape_failure},
    render_composited::render_composited_dmabuf_frame_for_slot,
    render_cpu::render_composited_cpu_fallback_frame_for_slot,
    runtime::{CompositedFrameError, DrmOutputSlot, DrmRuntime},
    scanout_eval::{
        CaptureTapEvalCaps, MultiPlaneScanoutEvalInput, evaluate_drm_multi_plane_scanout_with_tap,
        has_potential_direct_scanout_candidate_for_output,
    },
};

#[derive(Debug, Clone, Copy)]
pub(super) struct CompositedRenderContext {
    pub(super) logical_rect: Rect,
    pub(super) pointer_on_this_output: bool,
    pub(super) desired_vrr: bool,
    pub(super) render_started_at: Instant,
}

fn take_all_removed_panel_ids(rt: &mut DrmRuntime) -> Vec<kylver_gpu::PanelId> {
    rt.state
        .shell
        .take_removed_panel_ids()
        .into_iter()
        .chain(rt.state.rune_surfaces.take_removed_panel_ids())
        .collect()
}

fn prune_slot_foreign_state(
    rt: &mut DrmRuntime,
    evicted: &[ClientBufferId],
    evicted_foreign_windows: &[u64],
) {
    if !evicted.is_empty() {
        rt.scene.evict_client_buffers(evicted);
    }
    if evicted.is_empty() && evicted_foreign_windows.is_empty() {
        return;
    }
    for slot in rt.outputs.values_mut() {
        slot.cross_gpu.prune_logged_late_foreign_buffers(evicted);
        for &pool_key in evicted_foreign_windows {
            slot.cross_gpu.evict_foreign_surface_state(pool_key);
        }
    }
}

pub(super) fn drain_drm_evictions(rt: &mut DrmRuntime) -> bool {
    let evicted = rt.state.take_evicted_client_buffers();
    let evicted_foreign_windows = rt.state.take_evicted_foreign_copy_windows();
    prune_slot_foreign_state(rt, &evicted, &evicted_foreign_windows);

    let removed_panel_ids = take_all_removed_panel_ids(rt);
    for &removed_id in &removed_panel_ids {
        let _ = rt.panel_host.unregister_panel(removed_id);
        let _ = rt
            .scene
            .compositor
            .evict_texture(SceneTextureKey::ShellPanel(removed_id));
    }

    let panel_host = &rt.panel_host;
    let (evicted_any, dead_ids, evicted_foreign_staging_keys) =
        super::gpu_state::drain_gpu_evictions(
            &mut rt.gpus,
            super::gpu_state::GpuEvictionBatch {
                evicted_client_buffers: &evicted,
                removed_panel_ids: &removed_panel_ids,
                evicted_foreign_copy_windows: &evicted_foreign_windows,
            },
            |panel_id| panel_host.panel(panel_id).is_some(),
        );
    if !dead_ids.is_empty() {
        rt.scene.evict_client_buffers(&dead_ids);
    }
    if !evicted_foreign_staging_keys.is_empty() {
        let _ = rt
            .scene
            .dmabuf_cache
            .evict_foreign_staging(&evicted_foreign_staging_keys);
    }
    evicted_any || !removed_panel_ids.is_empty() || !evicted_foreign_windows.is_empty()
}

pub(super) fn maintain_drm_wgpu_and_sync(rt: &mut DrmRuntime) -> ReclaimReport {
    let report = rt
        .wgpu_maintenance
        .run_poll(rt.panel_host.context(), &mut rt.explicit_sync);
    if !rt.pending_release_syncs.is_empty() {
        let _ = rt.pending_release_syncs.poll_completed();
    }
    rt.poll_deferred_gpu_pins();
    if rt.state.image_capture.has_polling_async_dmabuf_in_flight() {
        let released = rt
            .state
            .poll_async_dmabuf_jobs(rt.panel_host.context().device());
        for pin in released {
            rt.pinned_slots
                .release_slot(pin.output_id(), pin.slot_key());
        }
    }
    super::event_loop::drain_cancelled_async_capture_sources(rt);
    report
}

pub(super) fn flush_drm_wgpu_maintenance_if_needed(rt: &mut DrmRuntime) -> Option<ReclaimReport> {
    if drain_drm_evictions(rt) {
        rt.wgpu_maintenance.mark_dirty();
    }
    if rt
        .wgpu_maintenance
        .should_poll_post_turn(rt.explicit_sync.in_flight_batch_count() > 0)
    {
        Some(maintain_drm_wgpu_and_sync(rt))
    } else {
        None
    }
}

pub(super) fn prepare_drm_render_tick(rt: &mut DrmRuntime) {
    if rt.panel_host.gpu_lost() {
        recover_drm_gpu_lost(rt);
    }

    // Evict destroyed client buffers and closed panels BEFORE running the tick's single
    // non-blocking `wgpu::Device::poll(PollType::Poll)` so deferred resource drops are
    // reclaimed immediately on the same tick.
    let _ = drain_drm_evictions(rt);
    let _ = maintain_drm_wgpu_and_sync(rt);
    if !rt
        .state
        .hdr_store
        .prune_expired_calibration_patches(Instant::now())
        .is_empty()
    {
        rt.mark_all_enabled_outputs_dirty();
    }
    sync_all_hw_cursors(rt);
    super::dmabuf_feedback_sync::sync_allowed_secondary_scanout_formats(rt);
    super::dmabuf_feedback_sync::sync_all_per_surface_dmabuf_feedback(rt);
}

pub(super) fn render_drm_output_frame(rt: &mut DrmRuntime, output_id: OutputId) -> bool {
    let render_started_at = Instant::now();
    let Some(mut slot) = rt.outputs.remove(&output_id) else {
        return false;
    };
    if !slot.is_active() {
        rt.outputs.insert(output_id, slot);
        return false;
    }

    let logical_rect = slot.logical_rect(&rt.state);
    let pointer_on_this_output =
        slot.mirror_of.is_none() && pointer_belongs_to_output(&rt.state, output_id);
    sync_slot_content_type(rt, &mut slot);

    let desired_vrr = slot.desired_vrr(&rt.state);
    let render_ctx = CompositedRenderContext {
        logical_rect,
        pointer_on_this_output,
        desired_vrr,
        render_started_at,
    };

    let decision = evaluate_slot_scanout_decision(rt, &slot, &render_ctx);
    slot.scanout_stats.record_multi_plane(&decision);
    rt.scene.scanout_stats.record_multi_plane(&decision);

    if let Some(handled_capture) =
        try_slot_direct_scanout_path(rt, &mut slot, decision, &render_ctx)
    {
        reinsert_slot_and_sync_vrr(rt, output_id, slot);
        return handled_capture;
    }

    // Either Direct Scanout was not eligible or the fast path fell back at runtime; ensure shell
    // panel updates are never suppressed on composited frames.
    slot.last_frame_direct_scanout = false;
    slot.clear_async_flip_state();
    slot.last_direct_scanout_format = None;

    let (need_gpu_lost_recovery, ran_capture_pass) =
        render_slot_composited_with_fallback(rt, &mut slot, render_ctx);
    if slot.drm_surface.is_none() {
        teardown_detached_slot_after_escape_failure(rt, output_id, slot);
        if rt.session_active {
            reconcile_drm_outputs(rt, true);
        }
        if need_gpu_lost_recovery {
            recover_drm_gpu_lost(rt);
        }
        return ran_capture_pass;
    }
    reinsert_slot_and_sync_vrr(rt, output_id, slot);
    if need_gpu_lost_recovery {
        recover_drm_gpu_lost(rt);
    }
    ran_capture_pass
}

fn sync_slot_content_type(rt: &DrmRuntime, slot: &mut DrmOutputSlot) {
    let content_type_output = slot.mirror_of.unwrap_or(slot.output_id);
    let active_content_type = rt.state.active_output_content_type(content_type_output);
    let result = rt.gpu_active(slot.gpu_node).map(|gpu| {
        slot.content_type
            .apply(&gpu.drm, slot.connector, active_content_type)
    });
    if let Some(Err(err)) = result {
        debug!(
            output_id = ?slot.output_id,
            connector = %slot.name,
            ?active_content_type,
            error = %err,
            "failed to update DRM connector content type property"
        );
    }
}

fn evaluate_slot_scanout_decision(
    rt: &DrmRuntime,
    slot: &DrmOutputSlot,
    ctx: &CompositedRenderContext,
) -> MultiPlaneScanoutDecision {
    if rt.state.core.is_locked() {
        return MultiPlaneScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::SessionLocked,
        };
    }
    let candidate_present = slot.mirror_of.is_none()
        && has_potential_direct_scanout_candidate_for_output(
            &rt.state,
            slot.output_id,
            ctx.logical_rect,
        );
    if !candidate_present {
        return MultiPlaneScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::NotFullscreen,
        };
    }
    if slot.hdr_needs_modeset_commit {
        return MultiPlaneScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::ColorSpaceOrHdrTransformRequiresComposite,
        };
    }
    if rt.slot_uses_cpu_fallback(slot) {
        return MultiPlaneScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::UnsupportedFormatOrModifier,
        };
    }
    let async_flip_caps = rt.slot_async_flip_caps(slot);
    let disallow_overlays_for_capture_tap =
        super::direct_scanout_tap::output_has_capture_due_for_tap(&rt.state, slot.output_id);
    let secondary_reverse_copy_available = slot.gpu_node != rt.primary_node
        && rt
            .gpu_active(slot.gpu_node)
            .and_then(|g| g.transfer_ctx.as_ref())
            .is_some_and(|t| !t.is_device_lost())
        && rt.panel_host.context().supports_dmabuf_export()
        && !rt
            .panel_host
            .context()
            .capabilities()
            .is_software_rasterizer;
    let caps = OutputScanoutCaps {
        output_size: slot.physical_size,
        scale: slot.scale_f32(),
        transform: slot.output_transform(),
        primary_plane_formats: slot.primary_plane_formats.clone(),
        supports_explicit_sync: slot.supports_in_fence && rt.explicit_sync.is_explicit(),
        has_hardware_cursor: slot.hw_cursor.is_active(),
        has_ctm_color_override: !slot.hdr_enabled && slot.has_ctm_color_override,
        supports_async_flip: slot.async_flip_capable(async_flip_caps),
        tearing_policy: slot.tearing_policy,
        hdr_enabled: slot.hdr_enabled,
        output_transfer: if slot.hdr_enabled {
            kylver_gpu::ScanoutTransfer::St2084Pq
        } else {
            kylver_gpu::ScanoutTransfer::Sdr
        },
        output_primaries: if slot.hdr_enabled {
            kylver_gpu::ScanoutPrimaries::Bt2020
        } else {
            kylver_gpu::ScanoutPrimaries::Rec709
        },
        has_output_hdr_shader_override: slot.output_hdr_shader_override_active(&rt.state),
        disallow_overlays_for_capture_tap,
    };
    evaluate_drm_multi_plane_scanout_with_tap(
        MultiPlaneScanoutEvalInput {
            state: &rt.state,
            scene: &rt.scene,
            panel_host: &rt.panel_host,
            output_id: slot.output_id,
            logical_rect: ctx.logical_rect,
            pointer_on_this_output: ctx.pointer_on_this_output,
            caps: &caps,
            overlay_planes: &slot.overlay_plane_caps,
        },
        CaptureTapEvalCaps {
            rejected_capture_tap_formats: Some(&slot.rejected_capture_tap_formats),
            secondary_reverse_copy_available,
            supports_rotated_tap: rt.scene.has_capture_context(),
        },
    )
}

fn try_slot_direct_scanout_path(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    decision: MultiPlaneScanoutDecision,
    ctx: &CompositedRenderContext,
) -> Option<bool> {
    if rt.state.core.is_locked() {
        return None;
    }
    let MultiPlaneScanoutDecision::DirectScanout {
        window_id,
        buffer_id,
        format,
        overlays,
        allow_async_flip,
    } = decision
    else {
        return None;
    };
    let req = DirectScanoutRequest {
        window_id,
        buffer_id: ClientBufferId(buffer_id),
        format,
        overlays: &overlays,
        allow_async_flip,
        desired_vrr: ctx.desired_vrr,
        pointer_on_this_output: ctx.pointer_on_this_output,
        render_started_at: ctx.render_started_at,
    };
    match try_direct_scanout_frame_for_slot(rt, slot, req) {
        Ok(handled_capture) => {
            slot.last_frame_direct_scanout = true;
            Some(handled_capture)
        }
        Err(fallback_reason) => {
            slot.scanout_stats.record_fallback(fallback_reason);
            rt.scene.scanout_stats.record_fallback(fallback_reason);
            None
        }
    }
}

fn handle_cpu_fallback_frame(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    ctx: CompositedRenderContext,
) -> (bool, bool) {
    super::cross_gpu::cancel_pending_foreign_acquire_waits(
        &mut rt.explicit_sync,
        &mut slot.cross_gpu.pending_foreign_acquire_waits,
    );
    super::cross_gpu::drain_and_wait_foreign_copy_sync_fds(
        &mut slot.cross_gpu.pending_foreign_copy_sync_fds,
    );
    let mut need_gpu_lost_recovery = false;
    let ran_capture = match render_composited_cpu_fallback_frame_for_slot(rt, slot, ctx) {
        Ok(ran) => ran,
        Err(err) => {
            if matches!(err, GpuError::DeviceLost) {
                need_gpu_lost_recovery = true;
            } else {
                warn!(
                    output_id = ?slot.output_id,
                    connector = %slot.name,
                    error = %err,
                    "failed to render DRM CPU-fallback frame"
                );
                schedule_modeset_retry_if_armed(slot, rt.session_active);
            }
            false
        }
    };
    super::foreign_surface_sync::flush_pending_foreign_r_done(rt, slot, None);
    (need_gpu_lost_recovery, ran_capture)
}

fn render_slot_composited_with_fallback(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    ctx: CompositedRenderContext,
) -> (bool, bool) {
    let mut need_gpu_lost_recovery = false;
    let mut handled = false;
    let mut ran_capture = false;

    if !rt.slot_uses_cpu_fallback(slot) {
        super::foreign_surface_sync::prepare_foreign_surfaces_for_slot(rt, slot);
        let (dmabuf_handled, dmabuf_gpu_lost, dmabuf_ran_capture) =
            try_dmabuf_composited_path(rt, slot, ctx);
        handled = dmabuf_handled;
        need_gpu_lost_recovery = dmabuf_gpu_lost;
        ran_capture = dmabuf_ran_capture;
    }

    if !handled {
        let (cpu_gpu_lost, cpu_ran_capture) = handle_cpu_fallback_frame(rt, slot, ctx);
        need_gpu_lost_recovery |= cpu_gpu_lost;
        ran_capture |= cpu_ran_capture;
    }
    (need_gpu_lost_recovery, ran_capture)
}

fn schedule_modeset_retry_if_armed(slot: &mut DrmOutputSlot, session_active: bool) {
    slot.needs_redraw = slot.hdr_needs_modeset_commit;
    if session_active
        && !slot.kms_error_escalation.is_exhausted()
        && (slot.first_frame || slot.hdr_needs_modeset_commit)
        && slot.busy_retry_at.is_none()
    {
        slot.busy_retry_at = Some(Instant::now() + HDR_MODESET_RETRY_BACKOFF);
    }
}

fn try_dmabuf_composited_path(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    ctx: CompositedRenderContext,
) -> (bool, bool, bool) {
    match render_composited_dmabuf_frame_for_slot(rt, slot, ctx) {
        Ok(ran_capture) => (true, false, ran_capture),
        Err(CompositedFrameError::DeviceLost) => (true, true, false),
        Err(CompositedFrameError::FallbackToCpu(reason)) => {
            if slot.hdr_enabled {
                warn!(
                    output_id = ?slot.output_id,
                    connector = %slot.name,
                    reason = %reason,
                    "HDR DMA-BUF scanout path failed; reverting fail-closed to SDR before CPU fallback"
                );
                revert_slot_hdr_to_sdr_fail_closed(rt, slot);
            } else {
                warn!(
                    output_id = ?slot.output_id,
                    connector = %slot.name,
                    reason = %reason,
                    "DMA-BUF scanout slot path unavailable; falling back to CPU dumb-buffer scanout"
                );
            }
            (false, false, false)
        }
        Err(CompositedFrameError::HdrRevertedToSdr) => (true, false, false),
        Err(CompositedFrameError::Busy) => {
            debug!(
                output_id = ?slot.output_id,
                connector = %slot.name,
                "DRM commit returned EBUSY; keeping output dirty for short backoff retry"
            );
            slot.busy_retry_at = Some(Instant::now() + DRM_EBUSY_RETRY_DELAY);
            slot.needs_redraw = true;
            (true, false, false)
        }
        Err(CompositedFrameError::Inactive) => {
            debug!(
                output_id = ?slot.output_id,
                connector = %slot.name,
                "DRM device inactive during composited commit; skipping retry and escalation"
            );
            (true, false, false)
        }
        Err(CompositedFrameError::RetryLater(reason)) => {
            warn!(
                output_id = ?slot.output_id,
                connector = %slot.name,
                reason = %reason,
                "failed to render composited DRM DMA-BUF frame"
            );
            schedule_modeset_retry_if_armed(slot, rt.session_active);
            (true, false, false)
        }
    }
}

fn reinsert_slot_and_sync_vrr(rt: &mut DrmRuntime, output_id: OutputId, slot: DrmOutputSlot) {
    let (vrr_capable, vrr_active) = (slot.vrr.is_capable(), slot.vrr.is_active());
    rt.outputs.insert(output_id, slot);
    let _ = rt
        .state
        .set_output_vrr_state(output_id, vrr_capable, vrr_active);
}

pub(super) fn recover_drm_gpu_lost(rt: &mut DrmRuntime) {
    warn!(
        "GPU_LOST detected on DRM backend; running full Stage B Vulkan recovery across all outputs"
    );
    rt.pending_release_syncs.signal_all_and_clear();
    rt.explicit_sync.reset_for_gpu_lost();
    rt.state.image_capture.fail_pending_async_shm_for_gpu_lost();
    rt.clear_async_capture_runtime();
    // Drain D's in-flight transfers and evict D's imported staging VkImages strictly BEFORE
    // `rt.scene.reset_for_gpu_lost` destroys R's old VkDevice.
    super::cross_gpu::evict_secondary_staging_for_primary_gpu_lost(rt);
    rt.clear_all_gpu_fb_caches();
    reset_all_slots_for_gpu_lost(rt);

    if let Err(err) = rt.scene.reset_for_gpu_lost(&mut rt.panel_host) {
        warn!(error = %err, "failed to recreate VulkanHostContext / StageBSceneHost after GPU_LOST");
        return;
    }

    rt.explicit_sync = ExplicitSyncPool::new(rt.panel_host.context());
    rt.wgpu_maintenance.reset();
    super::cross_gpu::probe_all_active_secondary_gpu_tiers(rt);
    let primary_formats = rt.primary_plane_formats_for_dmabuf();
    let capture_modifiers = if rt
        .panel_host
        .context()
        .capabilities()
        .supports_dmabuf_export
    {
        rt.panel_host.context().capture_format_modifiers()
    } else {
        &[]
    };
    let _ = rt.state.init_dmabuf_from_vulkan_with_capture(
        rt.panel_host.context().drm_format_modifiers(),
        capture_modifiers,
        Some(&primary_formats),
        Some(rt.render_node.dev_id()),
    );
    super::hdr::validator::refresh_drm_validator_snapshot(rt);
    let _ = rt
        .state
        .update_drm_syncobj_device(rt.primary_gpu().drm_fd.clone());
    rt.state.shell.send_gpu_reset();
    rt.state.shell.notify_desktop_gpu_reset();
    rt.state.rune_surfaces.send_gpu_reset();
    rt.mark_all_enabled_outputs_dirty();
    info!("Stage B DRM GPU_LOST recovery completed");
}

fn reset_all_slots_for_gpu_lost(rt: &mut DrmRuntime) {
    let mut reset_vrr_ids: Vec<(OutputId, bool)> = Vec::new();
    for (&output_id, slot) in &mut rt.outputs {
        slot.discard_pending_feedbacks();
        slot.drain_direct_scanout_releases();
        // Drop per-slot linear HDR scene target strictly BEFORE `rt.scene.reset_for_gpu_lost`
        // destroys the old `VkDevice`.
        rt.scene.clear_hdr_scene_ring(&mut slot.hdr_scene_target);
        slot.cross_gpu.clear();
        slot.scanout_swapchain.clear();
        slot.cpu_fallback.clear();
        slot.backdrop_blur.invalidate();
        // Preserve `slot.active_overlay_planes` and `slot.primary_plane_has_damage_clips` so the
        // next atomic commit disables any overlay planes still active on the CRTC and performs a
        // synchronous flip that explicitly clears any pre-`GPU_LOST` `FB_DAMAGE_CLIPS` to `0`.
        if let Some(swapchain) = slot.gbm_swapchain.as_mut() {
            swapchain.reset_buffers();
        }
        slot.damage_tracker.invalidate_full();
        slot.last_frame_direct_scanout = false;
        slot.clear_async_flip_state();
        slot.last_direct_scanout_format = None;
        slot.rejected_async_flip_formats.clear();
        slot.rejected_capture_tap_formats.clear();
        slot.scheduler.reset_vblank_phase();
        slot.vrr.reset_committed_state();
        if slot.hdr_enabled {
            slot.hdr.invalidate_cache();
            slot.hdr_needs_modeset_commit = true;
        }
        reset_vrr_ids.push((output_id, slot.vrr.is_capable()));
    }
    for (output_id, capable) in reset_vrr_ids {
        let _ = rt.state.set_output_vrr_state(output_id, capable, false);
    }
}
