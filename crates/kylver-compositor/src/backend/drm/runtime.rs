// SPDX-License-Identifier: MIT

use kylver_gpu::wgpu;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

use kylver_core::{OutputId, PowerButtonAction, Rect, Size};
use kylver_gpu::{
    BackdropBlurPipeline, DirectScanoutStats, ExplicitSyncPool, MemfdPanelHost, OutputTransform,
    OverlayPlaneCaps, PanelId, ReclaimReport, ScanoutCpuFallback, ScanoutFormatModifier,
    ScanoutSwapchain, TearingPolicy, VulkanHostContext,
};
use kylver_protocol::wayland::server::kylver_shell_manager_v1::PanelRole;
use smithay::{
    backend::{
        allocator::{
            Slot, Swapchain,
            gbm::{GbmAllocator, GbmBuffer},
        },
        drm::{DrmDeviceFd, DrmNode, DrmSurface, PlaneDamageClips, gbm::GbmFramebuffer},
        renderer::utils::Buffer as RendererBuffer,
        session::libseat::LibSeatSession,
    },
    reexports::{
        calloop::{
            LoopHandle, RegistrationToken,
            timer::{TimeoutAction, Timer},
        },
        drm::control::{Mode, connector, crtc, plane, property},
        input::{Device as LibinputDevice, Libinput},
        wayland_server::DisplayHandle,
    },
};
use tracing::warn;

use super::{
    buffers::{CpuDumbRing, CpuDumbSlot},
    connectors::DiscoveredConnector,
    cursor_hw::DrmHardwareCursor,
    formats::ScanoutFormatSelection,
    gamma::DrmGammaController,
    gpu_lifecycle::GpuLifecyclePolicy,
    gpu_state::{ActiveDrmGpu, DrmGpuMetadata, DrmGpuSlot},
    hdr::{DrmHdrController, HDR_MODESET_RETRY_BACKOFF, validator::SharedDrmValidatorSnapshot},
    input::KeyboardLedTracker,
    modes::mode_refresh_mhz,
    scanout_eval::{
        has_potential_direct_scanout_candidate_for_output, panel_belongs_to_output_drm,
    },
    vrr::{DrmVrrController, VrrEvaluationContext},
};
use crate::{
    backend::{damage::OutputDamageTracker, scene::StageBSceneHost},
    color_management::edid_calibration_from_summary,
    ctm::{ColorTransformMatrix, DrmCtmController},
    dbus::DbusBridge,
    dpms::{DpmsController, DrmConnectorDpms, DrmLockPowerPolicy},
    edid::EdidHdrCapabilities,
    frame_scheduling::{
        FrameSchedulingConfig, FrameSchedulingMode, LateLatchBypassContext, OutputFrameScheduler,
        is_direct_scanout_tearing_eligible,
    },
    input_config::DeviceRegistry,
    ipc::IpcServer,
    logind::LogindBridge,
    monitors::logical_output_size,
    presentation::{
        DrmAsyncFlipCaps, DrmContentTypeController, DrmPrimaryPlaneAsyncProps, LastVBlankSample,
        PendingPresentationFeedbacks, mode_frame_interval, surface_wants_async_flip,
    },
    state::KylverState,
    syncobj::PendingReleaseSyncQueue,
    xwayland::ManagedWindow,
};

pub(super) struct CachedOverlayFb {
    pub(super) target_generation: u64,
    pub(super) fb: Arc<GbmFramebuffer>,
    pub(super) width: u32,
    pub(super) height: u32,
}

pub(super) enum PresentedBuffer {
    CompositedGbm {
        _slot: Slot<GbmBuffer>,
    },
    CompositedGbmShared {
        _slot: Arc<Slot<GbmBuffer>>,
    },
    CompositedRenderZeroCopy {
        staging_key: u64,
        _fb: Arc<GbmFramebuffer>,
    },
    CompositedDumb {
        slot_index: usize,
        _slot: Arc<CpuDumbSlot>,
    },
    DirectScanout {
        _fb: Arc<GbmFramebuffer>,
        _overlay_fbs: Vec<Arc<GbmFramebuffer>>,
        _held_buffer: Option<RendererBuffer>,
        release: crate::syncobj::DirectScanoutRelease,
        tap_meta: Option<super::direct_scanout_tap::DirectScanoutTapMeta>,
    },
}

pub(super) struct PresentedFrame {
    pub(super) contents: crate::presentation::FrameContents,
    pub(super) receipts: super::receipts::FrameReceipts,
    pub(super) buffer: PresentedBuffer,
    pub(super) feedbacks: PendingPresentationFeedbacks,
    _damage_clips: Option<PlaneDamageClips>,
}

impl PresentedFrame {
    pub(super) const fn new(
        buffer: PresentedBuffer,
        feedbacks: PendingPresentationFeedbacks,
        contents: crate::presentation::FrameContents,
        receipts: super::receipts::FrameReceipts,
    ) -> Self {
        Self {
            buffer,
            feedbacks,
            contents,
            receipts,
            _damage_clips: None,
        }
    }

    pub(super) fn composited(
        buffer: PresentedBuffer,
        feedbacks: PendingPresentationFeedbacks,
        contents: crate::presentation::FrameContents,
        receipts: super::receipts::FrameReceipts,
        damage_clips: Option<PlaneDamageClips>,
    ) -> Self {
        Self {
            _damage_clips: damage_clips,
            ..Self::new(buffer, feedbacks, contents, receipts)
        }
    }

    pub(super) const fn dumb_slot_index(&self) -> Option<usize> {
        match &self.buffer {
            PresentedBuffer::CompositedDumb { slot_index, .. } => Some(*slot_index),
            PresentedBuffer::CompositedGbm { .. }
            | PresentedBuffer::CompositedGbmShared { .. }
            | PresentedBuffer::CompositedRenderZeroCopy { .. }
            | PresentedBuffer::DirectScanout { .. } => None,
        }
    }

    pub(super) const fn staging_key(&self) -> Option<u64> {
        match &self.buffer {
            PresentedBuffer::CompositedRenderZeroCopy { staging_key, .. } => Some(*staging_key),
            PresentedBuffer::CompositedGbm { .. }
            | PresentedBuffer::CompositedGbmShared { .. }
            | PresentedBuffer::CompositedDumb { .. }
            | PresentedBuffer::DirectScanout { .. } => None,
        }
    }

    pub(super) fn drain_direct_scanout_release(&mut self) -> bool {
        match &mut self.buffer {
            PresentedBuffer::DirectScanout { release, .. } => release.signal_now(),
            PresentedBuffer::CompositedGbm { .. }
            | PresentedBuffer::CompositedGbmShared { .. }
            | PresentedBuffer::CompositedRenderZeroCopy { .. }
            | PresentedBuffer::CompositedDumb { .. } => false,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct DrmAsyncFlipIdleCbState {
    post_flip_idle_cb_ready: bool,
}

impl DrmAsyncFlipIdleCbState {
    pub(super) const fn is_ready(&self) -> bool {
        self.post_flip_idle_cb_ready
    }

    pub(super) fn on_vblank(
        &mut self,
        last_frame_direct_scanout: bool,
        last_frame_async_flip: bool,
    ) {
        self.post_flip_idle_cb_ready = last_frame_direct_scanout && last_frame_async_flip;
    }

    pub(super) fn consume(&mut self) {
        self.post_flip_idle_cb_ready = false;
    }

    pub(super) fn reset(&mut self) {
        self.post_flip_idle_cb_ready = false;
    }
}

pub(super) const MAX_KMS_ERROR_ESCALATIONS: u32 = 3;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct KmsErrorEscalationState {
    attempts: u32,
    hdr_recovery_pending: bool,
    exhausted: bool,
}

impl KmsErrorEscalationState {
    pub(super) const fn new() -> Self {
        Self {
            attempts: 0,
            hdr_recovery_pending: false,
            exhausted: false,
        }
    }

    pub(super) const fn is_exhausted(self) -> bool {
        self.exhausted
    }

    pub(super) const fn is_hdr_recovery_pending(self) -> bool {
        self.hdr_recovery_pending
    }

    #[cfg(test)]
    pub(super) const fn attempts(self) -> u32 {
        self.attempts
    }

    pub(super) fn record_failure(
        &mut self,
        base_backoff: Duration,
        hdr_enabled: bool,
    ) -> Option<Duration> {
        if self.attempts >= MAX_KMS_ERROR_ESCALATIONS {
            self.exhausted = true;
            self.hdr_recovery_pending = false;
            return None;
        }
        let shift = self.attempts.min(4);
        self.attempts = self.attempts.saturating_add(1);
        if hdr_enabled {
            self.hdr_recovery_pending = true;
        }
        Some(base_backoff.saturating_mul(1_u32 << shift))
    }

    pub(super) fn reset(&mut self) {
        self.attempts = 0;
        self.hdr_recovery_pending = false;
        self.exhausted = false;
    }
}

pub(super) struct KmsModesetEscalationTarget<'a> {
    pub(super) hdr_enabled: bool,
    pub(super) first_frame: &'a mut bool,
    pub(super) hdr_needs_modeset_commit: &'a mut bool,
    pub(super) needs_redraw: &'a mut bool,
    pub(super) busy_retry_at: &'a mut Option<Instant>,
}

pub(super) fn escalate_modeset_flags_after_kms_error(
    escalation: &mut KmsErrorEscalationState,
    target: KmsModesetEscalationTarget<'_>,
    session_active: bool,
    is_inactive_error: bool,
    now: Instant,
) -> bool {
    if !session_active || is_inactive_error {
        return false;
    }
    if let Some(backoff) = escalation.record_failure(HDR_MODESET_RETRY_BACKOFF, target.hdr_enabled)
    {
        *target.first_frame = true;
        if target.hdr_enabled {
            *target.hdr_needs_modeset_commit = true;
        }
        *target.busy_retry_at = Some(now + backoff);
        true
    } else {
        *target.first_frame = false;
        *target.hdr_needs_modeset_commit = false;
        *target.needs_redraw = false;
        *target.busy_retry_at = None;
        false
    }
}

pub(super) struct DrmOutputSlot {
    pub(super) gpu_node: DrmNode,
    pub(super) output_id: OutputId,
    pub(super) raw_connector_name: String,
    pub(super) name: String,
    pub(super) connector: connector::Handle,
    pub(super) crtc: crtc::Handle,
    pub(super) drm_surface: Option<DrmSurface>,
    pub(super) available_modes: Vec<Mode>,
    pub(super) current_mode: Mode,
    pub(super) physical_size: Size,
    pub(super) scale_120: u32,
    pub(super) transform: u8,
    pub(super) mirror_of: Option<OutputId>,
    pub(super) enabled: bool,
    pub(super) primary_plane_formats: Vec<ScanoutFormatModifier>,
    pub(super) primary_plane_supported_transforms: Vec<OutputTransform>,
    pub(super) primary_async_props: DrmPrimaryPlaneAsyncProps,
    pub(super) primary_fb_damage_clips_prop: Option<property::Handle>,
    pub(super) primary_plane_has_damage_clips: bool,
    pub(super) overlay_plane_handles: Vec<plane::Handle>,
    pub(super) overlay_plane_caps: Vec<OverlayPlaneCaps>,
    pub(super) overlay_plane_supported_transforms: Vec<Vec<OutputTransform>>,
    pub(super) active_overlay_planes: Vec<plane::Handle>,
    pub(super) hw_cursor: DrmHardwareCursor,
    pub(super) ctm: DrmCtmController,
    pub(super) gamma: DrmGammaController,
    pub(super) content_type: DrmContentTypeController,
    pub(super) dpms_prop: DrmConnectorDpms,
    pub(super) vrr: DrmVrrController,
    pub(super) supports_in_fence: bool,
    pub(super) tearing_policy: TearingPolicy,
    pub(super) scanout_config: ScanoutFormatSelection,
    pub(super) gbm_swapchain: Option<Swapchain<GbmAllocator<DrmDeviceFd>>>,
    pub(super) scanout_swapchain: ScanoutSwapchain,
    pub(super) cross_gpu: super::cross_gpu::CrossGpuOutputState,
    pub(super) cpu_dumb_ring: CpuDumbRing,
    pub(super) cpu_fallback: ScanoutCpuFallback,
    pub(super) backdrop_blur: BackdropBlurPipeline,
    pub(super) damage_tracker: OutputDamageTracker,
    pub(super) rendered: crate::presentation::FrameContents,
    pub(super) current_frame: Option<PresentedFrame>,
    pub(super) pending_frame: Option<PresentedFrame>,
    pub(super) last_vblank: Option<LastVBlankSample>,
    pub(super) vblank_pending: bool,
    pub(super) scheduler: OutputFrameScheduler,
    pub(super) busy_retry_at: Option<Instant>,
    pub(super) dpms_off: bool,
    pub(super) locked_frame_pending: bool,
    pub(super) locked_frame_presented: bool,
    pub(super) session_lock_frame_pending: bool,
    pub(super) needs_redraw: bool,
    pub(super) first_frame: bool,
    pub(super) last_frame_direct_scanout: bool,
    pub(super) last_frame_async_flip: bool,
    pub(super) async_flip_idle_cb: DrmAsyncFlipIdleCbState,
    pub(super) last_direct_scanout_format: Option<ScanoutFormatModifier>,
    pub(super) rejected_async_flip_formats: HashSet<ScanoutFormatModifier>,
    pub(super) rejected_capture_tap_formats: HashSet<ScanoutFormatModifier>,
    pub(super) scanout_stats: DirectScanoutStats,
    pub(super) direct_scanout_hits: u64,
    pub(super) shader_ctm: Option<ColorTransformMatrix>,
    pub(super) has_ctm_color_override: bool,
    pub(super) last_night_light_sync: Option<(bool, u32)>,
    pub(super) hw_ctm_failure_logged: bool,
    pub(super) last_client_frame_cb: Instant,
    pub(super) pending_overlay_frame_dones: Vec<(PanelId, u32, u32)>,
    pub(super) edid_hdr_caps: EdidHdrCapabilities,
    pub(super) hdr: DrmHdrController,
    pub(super) hdr_enabled: bool,
    pub(super) hdr_scene_target: Option<crate::backend::scene::HdrSceneRing>,
    pub(super) hdr_needs_modeset_commit: bool,
    pub(super) sync_sdr_pending_mode: Option<Mode>,
    pub(super) deferred_hdr_mode_sync: Option<Mode>,
    pub(super) kms_error_escalation: KmsErrorEscalationState,
}

pub(super) fn has_calibration_shader_override(
    state: &KylverState,
    output_id: OutputId,
    hdr_enabled: bool,
) -> bool {
    let cal_state = state.hdr_store.calibration();
    cal_state.has_active_lut(output_id, hdr_enabled) || cal_state.has_active_patch(output_id)
}

impl DrmOutputSlot {
    pub(super) fn take_receipts(&self, rt: &mut DrmRuntime) -> super::receipts::FrameReceipts {
        super::receipts::FrameReceipts::collect(
            &mut rt.state,
            &self.rendered,
            self.mirror_of,
            |source| {
                rt.outputs
                    .get(&source)
                    .is_some_and(DrmOutputSlot::is_active)
            },
        )
    }

    pub(super) const fn is_active(&self) -> bool {
        self.enabled && !self.dpms_off
    }

    pub(super) fn surface_is_legacy(&self) -> bool {
        self.drm_surface.as_ref().is_none_or(DrmSurface::is_legacy)
    }

    pub(super) fn surface_is_active(&self) -> bool {
        self.drm_surface.as_ref().is_some_and(DrmSurface::is_active)
    }

    pub(super) fn surface_plane(&self) -> Option<plane::Handle> {
        self.drm_surface.as_ref().map(DrmSurface::plane)
    }

    pub(super) fn has_pending_modeset_commit(&self) -> bool {
        self.hdr_needs_modeset_commit
            || (!self.hdr_enabled
                && self
                    .drm_surface
                    .as_ref()
                    .is_some_and(DrmSurface::commit_pending))
    }

    pub(super) fn clear_async_flip_state(&mut self) {
        self.last_frame_async_flip = false;
        self.async_flip_idle_cb.reset();
    }

    pub(super) fn async_flip_capable(&self, caps: DrmAsyncFlipCaps) -> bool {
        let is_legacy = self.surface_is_legacy();
        caps.supports_for_surface(is_legacy)
            && (is_legacy || self.primary_async_props.fb_id.is_some())
    }

    pub(super) fn effective_hdr_calibration(
        &self,
        state: &KylverState,
    ) -> kylver_core::hdr::EffectiveOutputCalibration {
        let (serial, edid_cal) = state
            .outputs
            .get(self.output_id)
            .map(|m| {
                let s = (!m.info.serial.trim().is_empty()).then(|| m.info.serial.clone());
                (s, edid_calibration_from_summary(&m.info))
            })
            .unwrap_or_default();
        state
            .hdr_store
            .effective_calibration(&self.name, serial.as_deref(), edid_cal)
    }

    pub(super) fn output_hdr_shader_override_active(&self, state: &KylverState) -> bool {
        if has_calibration_shader_override(state, self.output_id, self.hdr_enabled) {
            return true;
        }
        if !self.hdr_enabled {
            return false;
        }
        let cal = self.effective_hdr_calibration(state);
        let serial = state
            .outputs
            .get(self.output_id)
            .and_then(|m| (!m.info.serial.trim().is_empty()).then_some(m.info.serial.as_str()));
        let has_peak_clamp = state
            .hdr_store
            .output_config_for(&self.name, serial)
            .is_some_and(|c| {
                matches!(
                    c.output_max_nits_clamp,
                    kylver_tokens::hdr::ClearableF32::Value(_)
                )
            });
        let night_light_active = state.night_light.effective_kelvin() < 6500;
        (cal.global_hdr_luminance_scale - 1.0).abs() > f32::EPSILON
            || has_peak_clamp
            || night_light_active
    }

    pub(super) fn output_default_sdr_eotf(
        &self,
        state: &KylverState,
    ) -> kylver_tokens::hdr::SdrEotfMode {
        let serial = state
            .outputs
            .get(self.output_id)
            .and_then(|m| (!m.info.serial.trim().is_empty()).then_some(m.info.serial.as_str()));
        let (sdr_defaults, _) = kylver_core::hdr::resolve_output_defaults(
            state.hdr_store.defaults(),
            state.hdr_store.output_config_for(&self.name, serial),
        );
        sdr_defaults.eotf
    }

    pub(super) fn discard_pending_feedbacks(&mut self) {
        if let Some(frame) = self.pending_frame.as_mut() {
            let _ = frame.feedbacks.discard_in_place();
        }
    }

    pub(super) fn drain_direct_scanout_releases(&mut self) {
        if let Some(frame) = self.pending_frame.as_mut() {
            let _ = frame.drain_direct_scanout_release();
        }
        if let Some(frame) = self.current_frame.as_mut() {
            let _ = frame.drain_direct_scanout_release();
        }
    }

    pub(super) fn physical_size_u32(&self) -> (u32, u32) {
        (
            u32::try_from(self.physical_size.width.max(1)).unwrap_or(1),
            u32::try_from(self.physical_size.height.max(1)).unwrap_or(1),
        )
    }

    pub(super) const fn output_transform(&self) -> OutputTransform {
        OutputTransform::from_quarter_turns(self.transform)
    }

    pub(super) fn scale_f32(&self) -> f32 {
        f32::from(u16::try_from(self.scale_120.clamp(60, 480)).unwrap_or(120)) / 120.0
    }

    pub(super) fn logical_rect(&self, state: &KylverState) -> Rect {
        state
            .outputs
            .get(self.output_id)
            .map(|managed| managed.logical_rect)
            .unwrap_or_else(|| {
                let (pw, ph) = self.physical_size_u32();
                let logical = logical_output_size(pw, ph, self.scale_120, self.transform);
                Rect::new(0.0, 0.0, logical.width as f32, logical.height as f32)
            })
    }

    pub(super) fn vrr_evaluation_context(&self, state: &KylverState) -> VrrEvaluationContext {
        let scene_output = self.mirror_of.unwrap_or(self.output_id);
        let has_fullscreen_surface = state.core.has_fullscreen_on_output(scene_output);
        let obscured_by_modal = output_obscured_by_modal(state, scene_output);
        VrrEvaluationContext {
            mode: self.vrr.mode(),
            vrr_capable: self.vrr.connector_capable(),
            has_vrr_prop: self.vrr.has_vrr_prop(),
            output_active: self.is_active(),
            has_fullscreen_surface,
            session_locked: state.core.is_locked(),
            overview_active: state.core.is_overview_active(),
            obscured_by_modal,
            workspace_sliding: state.reconciler.is_workspace_sliding(),
            has_active_grab: state.core.active_grab().is_some(),
        }
    }

    pub(super) fn desired_vrr(&self, state: &KylverState) -> bool {
        self.vrr.desired_enabled(self.vrr_evaluation_context(state))
    }

    pub(super) fn escalate_modeset_after_kms_error(
        &mut self,
        session_active: bool,
        is_inactive_error: bool,
        now: Instant,
    ) -> bool {
        let was_exhausted = self.kms_error_escalation.is_exhausted();
        let armed = escalate_modeset_flags_after_kms_error(
            &mut self.kms_error_escalation,
            KmsModesetEscalationTarget {
                hdr_enabled: self.hdr_enabled,
                first_frame: &mut self.first_frame,
                hdr_needs_modeset_commit: &mut self.hdr_needs_modeset_commit,
                needs_redraw: &mut self.needs_redraw,
                busy_retry_at: &mut self.busy_retry_at,
            },
            session_active,
            is_inactive_error,
            now,
        );
        if !armed && !was_exhausted && self.kms_error_escalation.is_exhausted() {
            warn!(
                output_id = ?self.output_id,
                connector = %self.name,
                hdr_enabled = self.hdr_enabled,
                max_escalations = MAX_KMS_ERROR_ESCALATIONS,
                "exhausted KMS error-escalation retry budget; stopping automatic ALLOW_MODESET retries until VBlank, resume, DPMS wake, or fail-closed SDR revert"
            );
        }
        armed
    }
}

pub(super) fn retire_presented_frame<D: 'static>(
    frame: PresentedFrame,
    loop_handle: &LoopHandle<'static, D>,
    pending_release_syncs: &mut PendingReleaseSyncQueue,
) {
    match frame.buffer {
        PresentedBuffer::DirectScanout {
            _fb,
            _overlay_fbs,
            _held_buffer,
            mut release,
            tap_meta: _,
        } => {
            if release.has_capture_fence() {
                release.retire_deferred(
                    loop_handle,
                    pending_release_syncs,
                    (_fb, _overlay_fbs, _held_buffer),
                );
            } else {
                let _ = release.signal_now();
            }
        }
        PresentedBuffer::CompositedGbm { .. }
        | PresentedBuffer::CompositedGbmShared { .. }
        | PresentedBuffer::CompositedRenderZeroCopy { .. }
        | PresentedBuffer::CompositedDumb { .. } => {}
    }
}

pub(super) fn retire_slot_presented_frames<D: 'static>(
    slot: &mut DrmOutputSlot,
    loop_handle: &LoopHandle<'static, D>,
    pending_release_syncs: &mut PendingReleaseSyncQueue,
) {
    if let Some(frame) = slot.pending_frame.take() {
        retire_presented_frame(frame, loop_handle, pending_release_syncs);
    }
    if let Some(frame) = slot.current_frame.take() {
        retire_presented_frame(frame, loop_handle, pending_release_syncs);
    }
}

pub(super) fn replace_slot_pending_frame<D: 'static>(
    slot: &mut DrmOutputSlot,
    frame: PresentedFrame,
    loop_handle: &LoopHandle<'static, D>,
    pending_release_syncs: &mut PendingReleaseSyncQueue,
) {
    if let Some(displaced) = slot.pending_frame.replace(frame) {
        retire_presented_frame(displaced, loop_handle, pending_release_syncs);
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct DrmWgpuMaintenance {
    dirty: bool,
    polled_this_turn: bool,
    poll_count: u64,
}

impl DrmWgpuMaintenance {
    pub(super) const fn new() -> Self {
        Self {
            dirty: false,
            polled_this_turn: false,
            poll_count: 0,
        }
    }

    pub(super) fn begin_turn(&mut self) {
        self.polled_this_turn = false;
    }

    pub(super) fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    pub(super) const fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub(super) const fn should_poll_post_turn(&self, has_in_flight_batches: bool) -> bool {
        !self.polled_this_turn && (self.dirty || has_in_flight_batches)
    }

    pub(super) fn record_poll(&mut self, still_has_in_flight_batches: bool) {
        self.dirty = still_has_in_flight_batches;
        self.polled_this_turn = true;
        self.poll_count = self.poll_count.saturating_add(1);
    }

    pub(super) fn reset(&mut self) {
        self.dirty = false;
        self.polled_this_turn = false;
    }

    pub(super) fn run_poll(
        &mut self,
        ctx: &VulkanHostContext,
        explicit_sync: &mut ExplicitSyncPool,
    ) -> ReclaimReport {
        let mut report = explicit_sync.reclaim_completed_with_report(ctx);
        if !report.polled_wgpu && !ctx.gpu_lost() {
            let _ = ctx.device().poll(wgpu::PollType::Poll);
            report.polled_wgpu = true;
        }
        if report.polled_wgpu {
            self.record_poll(explicit_sync.in_flight_batch_count() > 0);
        }
        report
    }

    #[cfg(test)]
    pub(super) const fn poll_count(&self) -> u64 {
        self.poll_count
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct DrmLoopReadiness {
    pub(super) listener: bool,
    pub(super) wayland: bool,
    pub(super) xwayland: bool,
    pub(super) ipc: bool,
}

impl DrmLoopReadiness {
    pub(super) const fn initial() -> Self {
        Self {
            listener: true,
            wayland: true,
            xwayland: true,
            ipc: true,
        }
    }

    pub(super) const fn mark_listener_ready(&mut self) {
        self.listener = true;
    }

    pub(super) const fn mark_wayland_ready(&mut self) {
        self.wayland = true;
    }

    pub(super) const fn mark_xwayland_ready(&mut self) {
        self.xwayland = true;
    }

    pub(super) const fn mark_ipc_ready(&mut self) {
        self.ipc = true;
    }

    pub(super) const fn take(&mut self) -> Self {
        let taken = *self;
        *self = Self {
            listener: false,
            wayland: false,
            xwayland: false,
            ipc: false,
        };
        taken
    }

    pub(super) const fn should_accept_wayland(self) -> bool {
        self.listener
    }

    pub(super) const fn should_dispatch_wayland(self, accepted_new_clients: bool) -> bool {
        self.wayland || accepted_new_clients
    }

    pub(super) const fn should_dispatch_xwayland(
        self,
        needs_restart: bool,
        restart_due: bool,
    ) -> bool {
        self.xwayland || needs_restart || restart_due
    }

    pub(super) const fn should_poll_ipc(self, has_active_io: bool) -> bool {
        self.ipc || has_active_io
    }
}

#[derive(Debug, Default)]
pub(super) struct LateLatchTimer {
    token: Option<RegistrationToken>,
    armed_deadline: Option<Instant>,
}

impl LateLatchTimer {
    pub(super) const fn new() -> Self {
        Self {
            token: None,
            armed_deadline: None,
        }
    }

    pub(super) const fn is_armed(&self) -> bool {
        self.token.is_some()
    }

    #[cfg(test)]
    pub(super) const fn armed_deadline(&self) -> Option<Instant> {
        self.armed_deadline
    }

    pub(super) fn clear_fired(&mut self) {
        self.token = None;
        self.armed_deadline = None;
    }

    pub(super) fn disarm<D: 'static>(&mut self, loop_handle: &LoopHandle<'static, D>) {
        if let Some(token) = self.token.take() {
            loop_handle.remove(token);
        }
        self.armed_deadline = None;
    }

    pub(super) fn sync<D: 'static>(
        &mut self,
        loop_handle: &LoopHandle<'static, D>,
        target_deadline: Option<Instant>,
        on_fire: impl FnMut(&mut D) + 'static,
    ) {
        let Some(deadline) = target_deadline else {
            self.disarm(loop_handle);
            return;
        };
        if self.armed_deadline == Some(deadline) && self.token.is_some() {
            return;
        }
        self.disarm(loop_handle);
        let mut on_fire = on_fire;
        match loop_handle.insert_source(Timer::from_deadline(deadline), move |_, _, data| {
            on_fire(data);
            TimeoutAction::Drop
        }) {
            Ok(token) => {
                self.token = Some(token);
                self.armed_deadline = Some(deadline);
            }
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to arm DRM late-latch calloop timer; falling back to dispatch timeout"
                );
            }
        }
    }
}

pub struct DeferredGpuPin {
    output_id: Option<OutputId>,
    slot_key: Option<u64>,
    sync_fd: std::os::fd::OwnedFd,
    _source_pin: Option<crate::image_capture::CaptureSourcePin>,
    _submission: Option<crate::image_capture::AsyncCaptureSubmission>,
    _recording_planar_pin: Option<Arc<kylver_gpu::RecordingRingSlot>>,
    _recording_packed_pin: Option<Arc<kylver_gpu::PackedRecordingRingSlot>>,
    #[cfg(test)]
    _test_guard: Option<Box<dyn std::any::Any>>,
}

impl DeferredGpuPin {
    #[must_use]
    pub fn from_async_dmabuf(
        sync_fd: std::os::fd::OwnedFd,
        source_pin: Option<crate::image_capture::CaptureSourcePin>,
        submission: crate::image_capture::AsyncCaptureSubmission,
    ) -> Self {
        let output_id = source_pin
            .as_ref()
            .map(crate::image_capture::CaptureSourcePin::output_id);
        let slot_key = source_pin
            .as_ref()
            .map(crate::image_capture::CaptureSourcePin::slot_key);
        Self {
            output_id,
            slot_key,
            sync_fd,
            _source_pin: source_pin,
            _submission: Some(submission),
            _recording_planar_pin: None,
            _recording_packed_pin: None,
            #[cfg(test)]
            _test_guard: None,
        }
    }

    #[must_use]
    pub(crate) fn from_recording_pin(pin: crate::capture::RetiredRecordingPin) -> Self {
        let output_id = pin
            .source_pin
            .as_ref()
            .map(crate::image_capture::CaptureSourcePin::output_id);
        let slot_key = pin
            .source_pin
            .as_ref()
            .map(crate::image_capture::CaptureSourcePin::slot_key);
        Self {
            output_id,
            slot_key,
            sync_fd: pin.sync_fd,
            _source_pin: pin.source_pin,
            _submission: pin.submission,
            _recording_planar_pin: pin.planar_pin,
            _recording_packed_pin: pin.packed_pin,
            #[cfg(test)]
            _test_guard: None,
        }
    }

    #[cfg(test)]
    pub(super) fn for_test(
        output_id: Option<OutputId>,
        slot_key: Option<u64>,
        sync_fd: std::os::fd::OwnedFd,
        guard: impl std::any::Any + 'static,
    ) -> Self {
        Self {
            output_id,
            slot_key,
            sync_fd,
            _source_pin: None,
            _submission: None,
            _recording_planar_pin: None,
            _recording_packed_pin: None,
            _test_guard: Some(Box::new(guard)),
        }
    }

    #[must_use]
    pub const fn slot_key_pair(&self) -> Option<(OutputId, u64)> {
        match (self.output_id, self.slot_key) {
            (Some(oid), Some(key)) => Some((oid, key)),
            _ => None,
        }
    }
}

struct DeferredGpuPinEntry {
    output_id: Option<OutputId>,
    slot_key: Option<u64>,
    sync_fd: Option<std::os::fd::OwnedFd>,
    token: Option<RegistrationToken>,
    _source_pin: Option<crate::image_capture::CaptureSourcePin>,
    _submission: Option<crate::image_capture::AsyncCaptureSubmission>,
    _recording_planar_pin: Option<Arc<kylver_gpu::RecordingRingSlot>>,
    _recording_packed_pin: Option<Arc<kylver_gpu::PackedRecordingRingSlot>>,
    #[cfg(test)]
    _test_guard: Option<Box<dyn std::any::Any>>,
}

#[derive(Default)]
pub struct DeferredGpuPinReleaser {
    next_id: u64,
    entries: HashMap<u64, DeferredGpuPinEntry>,
}

impl DeferredGpuPinReleaser {
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_id: 1,
            entries: HashMap::new(),
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn defer_in<D: 'static>(
        &mut self,
        loop_handle: &LoopHandle<'static, D>,
        pin: DeferredGpuPin,
        mut on_ready: impl FnMut(u64, &mut D) + 'static,
    ) -> bool {
        use std::os::fd::AsFd;
        if matches!(
            crate::syncobj::poll_fd_ready(pin.sync_fd.as_fd(), Some(0)),
            Ok(true)
        ) {
            drop(pin);
            return false;
        }
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1).max(1);
        let source = smithay::reexports::calloop::generic::Generic::new(
            pin.sync_fd,
            smithay::reexports::calloop::Interest::READ,
            smithay::reexports::calloop::Mode::Level,
        );
        match loop_handle.insert_source(source, move |_, _, data| {
            on_ready(id, data);
            Ok(smithay::reexports::calloop::PostAction::Remove)
        }) {
            Ok(token) => {
                self.entries.insert(
                    id,
                    DeferredGpuPinEntry {
                        output_id: pin.output_id,
                        slot_key: pin.slot_key,
                        sync_fd: None,
                        token: Some(token),
                        _source_pin: pin._source_pin,
                        _submission: pin._submission,
                        _recording_planar_pin: pin._recording_planar_pin,
                        _recording_packed_pin: pin._recording_packed_pin,
                        #[cfg(test)]
                        _test_guard: pin._test_guard,
                    },
                );
            }
            Err(err) => {
                warn!(
                    error = %err.error,
                    "failed to register deferred GPU pin sync_file in calloop; falling back to polling"
                );
                let sync_fd = err.inserted.unwrap();
                self.entries.insert(
                    id,
                    DeferredGpuPinEntry {
                        output_id: pin.output_id,
                        slot_key: pin.slot_key,
                        sync_fd: Some(sync_fd),
                        token: None,
                        _source_pin: pin._source_pin,
                        _submission: pin._submission,
                        _recording_planar_pin: pin._recording_planar_pin,
                        _recording_packed_pin: pin._recording_packed_pin,
                        #[cfg(test)]
                        _test_guard: pin._test_guard,
                    },
                );
            }
        }
        true
    }

    pub fn complete(&mut self, id: u64) -> Option<(Option<OutputId>, Option<u64>)> {
        let entry = self.entries.remove(&id)?;
        Some((entry.output_id, entry.slot_key))
    }

    pub fn poll_completed(&mut self) -> Vec<(Option<OutputId>, Option<u64>)> {
        use std::os::fd::AsFd;
        let ready_ids: Vec<u64> = self
            .entries
            .iter()
            .filter_map(|(&id, entry)| {
                let fd = entry.sync_fd.as_ref()?;
                matches!(crate::syncobj::poll_fd_ready(fd.as_fd(), Some(0)), Ok(true)).then_some(id)
            })
            .collect();
        ready_ids
            .into_iter()
            .filter_map(|id| self.complete(id))
            .collect()
    }

    pub fn clear_for_gpu_lost<D: 'static>(&mut self, loop_handle: &LoopHandle<'static, D>) {
        for (_, entry) in self.entries.drain() {
            if let Some(token) = entry.token {
                loop_handle.remove(token);
            }
        }
    }
}

pub(super) struct DrmRuntime {
    pub(super) state: KylverState,
    pub(super) display_handle: DisplayHandle,
    pub(super) loop_handle: LoopHandle<'static, Self>,
    pub(super) session: LibSeatSession,
    pub(super) libinput_context: Libinput,
    pub(super) devices: DeviceRegistry,
    pub(super) keyboard_leds: KeyboardLedTracker<LibinputDevice>,
    pub(super) primary_node: DrmNode,
    pub(super) render_node: DrmNode,
    pub(super) allow_dormant_secondary: bool,
    pub(super) dormant_teardown_delay: Duration,
    pub(super) secondary_copy_mode: kylver_tokens::SecondaryCopyMode,
    pub(super) secondary_gpu_filter: super::gpu_discovery::SecondaryGpuFilter,
    pub(super) frame_scheduling_mode_override: Option<FrameSchedulingMode>,
    pub(super) render_margin_us_override: Option<u32>,
    pub(super) late_latch_timer: LateLatchTimer,
    pub(super) crtc_to_output: HashMap<(DrmNode, crtc::Handle), OutputId>,
    pub(super) overflow_connectors: BTreeMap<OutputId, (DrmNode, DiscoveredConnector)>,
    pub(super) connector_identities: super::display_batch::ConnectorIdentities,

    // Load-bearing drop order: `deferred_pin_releaser`, `outputs`, `explicit_sync`, `scene`,
    // `panel_host`, and `validator_snapshot` MUST all be declared BEFORE `gpus` so every GPU pin,
    // DrmSurface, Swapchain, PresentedBuffer, hw_cursor, Vulkan resource, and validator fd/gbm
    // drops before its owning ActiveDrmGpu. Always call `loop_handle.remove(notifier_token)` before
    // dropping an ActiveDrmGpu.
    pub(super) pinned_slots: crate::image_capture::OutputSlotPinRegistry,
    pub(super) deferred_pin_releaser: DeferredGpuPinReleaser,
    pub(super) dst_wait_tokens: HashMap<crate::image_capture::ImageCopyFrameId, RegistrationToken>,
    pub(super) async_dmabuf_tokens:
        HashMap<crate::image_capture::AsyncDmabufJobId, RegistrationToken>,
    pub(super) recorder_ipc_token: Option<(u64, RegistrationToken)>,
    pub(super) outputs: BTreeMap<OutputId, DrmOutputSlot>,
    pub(super) explicit_sync: ExplicitSyncPool,
    pub(super) pending_release_syncs: PendingReleaseSyncQueue,
    pub(super) wgpu_maintenance: DrmWgpuMaintenance,
    pub(super) loop_readiness: DrmLoopReadiness,
    pub(super) scene: StageBSceneHost,
    pub(super) panel_host: MemfdPanelHost,
    pub(super) validator_snapshot: Option<SharedDrmValidatorSnapshot>,
    pub(super) gpus: HashMap<DrmNode, DrmGpuSlot>,
    pub(super) ipc_server: Option<IpcServer>,
    pub(super) dbus_bridge: DbusBridge,
    pub(super) logind: LogindBridge,
    pub(super) dpms: DpmsController,
    pub(super) lock_policy: DrmLockPowerPolicy,
    pub(super) power_button_action: PowerButtonAction,
    pub(super) suspend_barrier_deadline: Option<Instant>,
    pub(super) locked_frame_submitted: bool,
    pub(super) consumed_ssd_buttons: HashSet<u32>,
    pub(super) session_active: bool,
    pub(super) last_inactive_frame_cb: Instant,
    pub(super) vt_switch_hdr_recovery_deadline: Option<Instant>,
    pub(super) last_empty_output_reprobe: Option<Instant>,
    pub(super) surface_feedback_cache: HashMap<
        smithay::reexports::wayland_server::backend::ObjectId,
        super::dmabuf_feedback_sync::SurfaceFeedbackCacheKey,
    >,
}

impl DrmRuntime {
    pub(super) fn defer_gpu_pin(&mut self, pin: DeferredGpuPin) {
        let slot_key = pin.slot_key_pair();
        if !self
            .deferred_pin_releaser
            .defer_in(&self.loop_handle, pin, |id, rt: &mut Self| {
                if let Some((Some(oid), Some(key))) = rt.deferred_pin_releaser.complete(id) {
                    rt.pinned_slots.release_slot(oid, key);
                }
            })
            && let Some((oid, key)) = slot_key
        {
            self.pinned_slots.release_slot(oid, key);
        }
    }

    pub(super) fn drain_retired_recording_pins(&mut self) {
        for pin in self.state.capture.take_retired_recording_pins() {
            self.defer_gpu_pin(DeferredGpuPin::from_recording_pin(pin));
        }
    }

    pub(super) fn poll_deferred_gpu_pins(&mut self) {
        if self.deferred_pin_releaser.is_empty() {
            return;
        }
        for (oid, key) in self.deferred_pin_releaser.poll_completed() {
            if let (Some(oid), Some(key)) = (oid, key) {
                self.pinned_slots.release_slot(oid, key);
            }
        }
    }

    pub(super) fn clear_async_capture_runtime(&mut self) {
        for (_, token) in self.dst_wait_tokens.drain() {
            self.loop_handle.remove(token);
        }
        for (_, token) in self.async_dmabuf_tokens.drain() {
            self.loop_handle.remove(token);
        }
        if let Some((_, token)) = self.recorder_ipc_token.take() {
            self.loop_handle.remove(token);
        }
        let evicted = self.state.capture.reset_recording_for_gpu_lost();
        self.scene.evict_recording_targets(&evicted);
        self.state
            .image_capture
            .fail_pending_async_dmabuf_for_gpu_lost();
        self.deferred_pin_releaser
            .clear_for_gpu_lost(&self.loop_handle);
        self.pinned_slots.clear();
    }

    pub(super) fn cleanup_async_capture_for_teardown(&mut self) {
        let _ = self
            .panel_host
            .context()
            .device()
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            });
        self.clear_async_capture_runtime();
    }

    pub(super) fn primary_gpu(&self) -> &ActiveDrmGpu {
        self.gpu_active(self.primary_node)
            .expect("primary DRM GPU must remain active")
    }

    pub(super) fn gpu_active(&self, node: DrmNode) -> Option<&ActiveDrmGpu> {
        self.gpus.get(&node).and_then(DrmGpuSlot::active)
    }

    pub(super) fn gpu_active_mut(&mut self, node: DrmNode) -> Option<&mut ActiveDrmGpu> {
        self.gpus.get_mut(&node).and_then(DrmGpuSlot::active_mut)
    }

    pub(super) fn gpu_meta(&self, node: DrmNode) -> Option<&DrmGpuMetadata> {
        self.gpus.get(&node).map(|slot| &slot.meta)
    }

    pub(super) fn gpu_node_for_dev_id(&self, dev_id: u64) -> Option<DrmNode> {
        self.gpus
            .keys()
            .copied()
            .find(|node| node.dev_id() == dev_id)
    }

    pub(super) fn gpu_lifecycle_policy(&self, node: DrmNode) -> GpuLifecyclePolicy {
        GpuLifecyclePolicy {
            is_primary: node == self.primary_node,
            allow_dormant_secondary: self.allow_dormant_secondary,
            dormant_teardown_delay: self.dormant_teardown_delay,
        }
    }

    pub(super) fn slot_async_flip_caps(&self, slot: &DrmOutputSlot) -> DrmAsyncFlipCaps {
        self.gpu_active(slot.gpu_node)
            .map_or_else(DrmAsyncFlipCaps::default, |gpu| gpu.async_flip_caps)
    }

    pub(super) fn slot_uses_cpu_fallback(&self, slot: &DrmOutputSlot) -> bool {
        if slot.gbm_swapchain.is_none() || !self.panel_host.context().supports_dmabuf_export() {
            return true;
        }
        if slot.gpu_node == self.primary_node {
            return false;
        }
        self.gpu_active(slot.gpu_node)
            .is_none_or(|gpu| gpu.presentation_tier.is_cpu_fallback())
    }

    pub(super) fn connected_output_count_for_gpu(&self, node: DrmNode) -> usize {
        self.outputs
            .values()
            .filter(|slot| slot.gpu_node == node)
            .count()
            + self
                .overflow_connectors
                .values()
                .filter(|(owner, _)| *owner == node)
                .count()
    }

    pub(super) fn active_gpu_nodes(&self) -> Vec<DrmNode> {
        let mut nodes: Vec<DrmNode> = self
            .gpus
            .iter()
            .filter(|(_, slot)| slot.is_active())
            .map(|(&node, _)| node)
            .collect();
        nodes.sort_by_key(DrmNode::dev_id);
        nodes
    }

    pub(super) fn dormant_gpu_nodes(&self) -> Vec<DrmNode> {
        let mut nodes: Vec<DrmNode> = self
            .gpus
            .iter()
            .filter(|(_, slot)| slot.is_dormant())
            .map(|(&node, _)| node)
            .collect();
        nodes.sort_by_key(DrmNode::dev_id);
        nodes
    }

    pub(super) fn clear_all_gpu_fb_caches(&mut self) {
        for slot in self.gpus.values_mut() {
            if let Some(active) = slot.active_mut() {
                active.clear_fb_caches();
            }
        }
    }

    pub(super) fn clear_all_gpu_overlay_fb_caches(&mut self) {
        for slot in self.gpus.values_mut() {
            if let Some(active) = slot.active_mut() {
                active.overlay_fb_cache.clear();
            }
        }
    }

    pub(super) fn effective_frame_scheduling_config(&self) -> FrameSchedulingConfig {
        self.state.frame_scheduling_config().with_overrides(
            self.frame_scheduling_mode_override,
            self.render_margin_us_override,
        )
    }

    pub(super) fn mark_all_enabled_outputs_dirty(&mut self) {
        for slot in self.outputs.values_mut() {
            if slot.is_active() {
                slot.needs_redraw = true;
            }
        }
    }

    pub(super) fn primary_plane_formats_for_dmabuf(&self) -> Vec<ScanoutFormatModifier> {
        let primary_id = self.state.primary_output().map(|o| o.id);
        primary_id
            .and_then(|id| self.outputs.get(&id))
            .filter(|s| s.gpu_node == self.primary_node)
            .or_else(|| {
                self.outputs
                    .values()
                    .find(|s| s.gpu_node == self.primary_node && s.enabled)
            })
            .or_else(|| {
                self.outputs
                    .values()
                    .find(|s| s.gpu_node == self.primary_node)
            })
            .map(|slot| slot.primary_plane_formats.clone())
            .unwrap_or_default()
    }
}

pub(super) enum CompositedFrameError {
    DeviceLost,
    FallbackToCpu(String),
    HdrRevertedToSdr,
    Busy,
    Inactive,
    RetryLater(String),
}

pub(super) fn slot_frame_interval(slot: &DrmOutputSlot) -> Duration {
    let refresh_mhz =
        u32::try_from(mode_refresh_mhz(&slot.current_mode).max(1_000)).unwrap_or(60_000);
    mode_frame_interval(refresh_mhz)
}

pub(super) fn slot_candidate_wants_async_flip(state: &KylverState, output_id: OutputId) -> bool {
    state
        .core
        .windows_back_to_front_on_output(output_id)
        .into_iter()
        .any(|win| {
            win.fullscreen
                && state
                    .windows
                    .get(&win.id)
                    .and_then(ManagedWindow::wl_surface)
                    .is_some_and(|wl| surface_wants_async_flip(&wl))
        })
}

pub(super) fn slot_direct_scanout_tearing_active(
    state: &KylverState,
    slot: &DrmOutputSlot,
    async_flip_caps: DrmAsyncFlipCaps,
) -> bool {
    let driver_supports_async_flip = slot.async_flip_capable(async_flip_caps);
    let has_direct_scanout_candidate = slot.mirror_of.is_none()
        && slot.tearing_policy != TearingPolicy::Off
        && driver_supports_async_flip
        && has_potential_direct_scanout_candidate_for_output(
            state,
            slot.output_id,
            slot.logical_rect(state),
        );
    let candidate_wants_async = has_direct_scanout_candidate
        && slot.tearing_policy == TearingPolicy::Fullscreen
        && slot_candidate_wants_async_flip(state, slot.output_id);
    is_direct_scanout_tearing_eligible(
        slot.mirror_of.is_some(),
        state.core.is_locked(),
        driver_supports_async_flip,
        slot.tearing_policy,
        has_direct_scanout_candidate,
        candidate_wants_async,
        slot.last_frame_direct_scanout && slot.last_frame_async_flip,
    )
}

pub(super) const fn slot_suppressed_for_vt_switch_hdr(
    rt_deadline: Option<Instant>,
    slot: &DrmOutputSlot,
) -> bool {
    rt_deadline.is_some() && slot.hdr_enabled
}

pub(super) fn slot_bypass_late_latch(
    state: &KylverState,
    slot: &DrmOutputSlot,
    async_flip_caps: DrmAsyncFlipCaps,
) -> bool {
    let direct_scanout_tearing_active =
        slot_direct_scanout_tearing_active(state, slot, async_flip_caps);
    let vrr_active_or_entering = slot.vrr.is_active() || slot.desired_vrr(state);
    LateLatchBypassContext {
        first_frame: slot.first_frame || slot.hdr_needs_modeset_commit,
        vrr_enabled: vrr_active_or_entering,
        direct_scanout_tearing_active,
        session_lock_pending: state.session_lock.is_output_pending_locked(slot.output_id),
    }
    .should_bypass()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::Write,
        os::unix::net::UnixStream,
        sync::atomic::{AtomicBool, Ordering},
    };

    struct DropFlag(Arc<AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    struct ReleaserTestState {
        releaser: DeferredGpuPinReleaser,
        pins: crate::image_capture::OutputSlotPinRegistry,
        callback_count: usize,
    }

    #[test]
    fn deferred_gpu_pin_releaser_keeps_pin_alive_until_sync_fd_signals() {
        let mut event_loop = smithay::reexports::calloop::EventLoop::<ReleaserTestState>::try_new()
            .expect("calloop EventLoop");
        let handle = event_loop.handle();
        let output_id = OutputId(7);
        let slot_key = 42;
        let (read_sock, mut write_sock) = UnixStream::pair().expect("UnixStream::pair");
        let dropped = Arc::new(AtomicBool::new(false));
        let mut state = ReleaserTestState {
            releaser: DeferredGpuPinReleaser::new(),
            pins: crate::image_capture::OutputSlotPinRegistry::new(),
            callback_count: 0,
        };
        assert!(state.pins.pin_slot(output_id, slot_key));

        let deferred = state.releaser.defer_in(
            &handle,
            DeferredGpuPin::for_test(
                Some(output_id),
                Some(slot_key),
                read_sock.into(),
                DropFlag(Arc::clone(&dropped)),
            ),
            |id, st: &mut ReleaserTestState| {
                st.callback_count += 1;
                if let Some((Some(oid), Some(key))) = st.releaser.complete(id) {
                    st.pins.release_slot(oid, key);
                }
            },
        );
        assert!(deferred);
        assert!(!dropped.load(Ordering::SeqCst));
        assert_eq!(state.releaser.len(), 1);
        assert!(!state.releaser.is_empty());
        assert!(!state.pins.can_accept_new_pin(output_id));

        event_loop
            .dispatch(Some(Duration::ZERO), &mut state)
            .expect("dispatch unsignaled");
        assert!(!dropped.load(Ordering::SeqCst));
        assert_eq!(state.callback_count, 0);
        assert!(!state.pins.can_accept_new_pin(output_id));

        write_sock.write_all(&[1]).expect("signal sync fd");
        event_loop
            .dispatch(Some(Duration::from_millis(50)), &mut state)
            .expect("dispatch signaled");
        assert!(dropped.load(Ordering::SeqCst));
        assert_eq!(state.callback_count, 1);
        assert_eq!(state.releaser.len(), 0);
        assert!(state.releaser.is_empty());
        assert!(state.pins.can_accept_new_pin(output_id));
    }

    #[test]
    fn deferred_gpu_pin_releaser_drops_already_signaled_pin_immediately() {
        let event_loop = smithay::reexports::calloop::EventLoop::<ReleaserTestState>::try_new()
            .expect("calloop EventLoop");
        let handle = event_loop.handle();
        let (read_sock, mut write_sock) = UnixStream::pair().expect("UnixStream::pair");
        write_sock.write_all(&[1]).expect("pre-signal sync fd");
        let dropped = Arc::new(AtomicBool::new(false));
        let mut state = ReleaserTestState {
            releaser: DeferredGpuPinReleaser::new(),
            pins: crate::image_capture::OutputSlotPinRegistry::new(),
            callback_count: 0,
        };

        let deferred = state.releaser.defer_in(
            &handle,
            DeferredGpuPin::for_test(None, None, read_sock.into(), DropFlag(Arc::clone(&dropped))),
            |_, st: &mut ReleaserTestState| st.callback_count += 1,
        );
        assert!(!deferred);
        assert!(dropped.load(Ordering::SeqCst));
        assert!(state.releaser.is_empty());
        assert_eq!(state.callback_count, 0);
    }

    #[test]
    fn deferred_gpu_pin_releaser_clear_for_gpu_lost_disarms_and_drops_pins() {
        let mut event_loop = smithay::reexports::calloop::EventLoop::<ReleaserTestState>::try_new()
            .expect("calloop EventLoop");
        let handle = event_loop.handle();
        let (read_sock, mut write_sock) = UnixStream::pair().expect("UnixStream::pair");
        let dropped = Arc::new(AtomicBool::new(false));
        let mut state = ReleaserTestState {
            releaser: DeferredGpuPinReleaser::new(),
            pins: crate::image_capture::OutputSlotPinRegistry::new(),
            callback_count: 0,
        };

        assert!(state.releaser.defer_in(
            &handle,
            DeferredGpuPin::for_test(
                Some(OutputId(3)),
                Some(9),
                read_sock.into(),
                DropFlag(Arc::clone(&dropped)),
            ),
            |_, st: &mut ReleaserTestState| st.callback_count += 1,
        ));
        assert!(!dropped.load(Ordering::SeqCst));

        state.releaser.clear_for_gpu_lost(&handle);
        assert!(dropped.load(Ordering::SeqCst));
        assert!(state.releaser.is_empty());

        assert_eq!(
            write_sock.write(&[1]).err().map(|err| err.kind()),
            Some(std::io::ErrorKind::BrokenPipe)
        );
        event_loop
            .dispatch(Some(Duration::ZERO), &mut state)
            .expect("dispatch after gpu lost clear");
        assert_eq!(state.callback_count, 0);
    }
}

pub(super) fn output_obscured_by_modal(state: &KylverState, scene_output: OutputId) -> bool {
    state
        .layer_shell
        .has_exclusive_overlay_on_output(scene_output)
        || state
            .shell
            .visible_panels_front_to_back()
            .into_iter()
            .any(|panel| {
                panel.visible
                    && panel.role == PanelRole::Modal
                    && panel_belongs_to_output_drm(panel, state, scene_output)
            })
}

#[cfg(test)]
mod layer_shell_vrr_tests {
    use super::*;
    use crate::backend::scene::layer_surfaces::test_helpers::{TestLayerClient, make_state};
    use kylver_core::Size;

    #[test]
    fn vrr_obscured_by_modal_detects_only_exclusive_overlay_on_scene_output() {
        let (mut display, mut state) = make_state(Size::new(1280, 720));
        let out_id = state.core.focused_output();
        assert!(!output_obscured_by_modal(&state, out_id));

        let mut client = TestLayerClient::connect(&mut display, &mut state);
        let _ = client.create_mapped_layer(&mut display, &mut state, 2, "top-excl", (200, 32), 1);
        assert!(!output_obscured_by_modal(&state, out_id));

        let _ = client.create_mapped_layer(&mut display, &mut state, 3, "ov-none", (200, 32), 0);
        assert!(!output_obscured_by_modal(&state, out_id));

        let _ =
            client.create_mapped_layer(&mut display, &mut state, 3, "ov-ondemand", (200, 32), 2);
        assert!(!output_obscured_by_modal(&state, out_id));

        let _ = client.create_mapped_layer(&mut display, &mut state, 3, "ov-excl", (200, 32), 1);
        assert!(output_obscured_by_modal(&state, out_id));
        assert!(!output_obscured_by_modal(&state, OutputId(99)));
    }
}
