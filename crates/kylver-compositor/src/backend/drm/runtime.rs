// SPDX-License-Identifier: MIT

//! Core DRM backend runtime structs (`DrmRuntime`, `DrmOutputSlot`), frame ownership,
//! readiness/maintenance trackers, late-latch calloop timer, and per-slot timing helpers.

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
            gbm::{GbmAllocator, GbmBuffer, GbmDevice},
        },
        drm::{
            DrmDevice, DrmDeviceFd, DrmNode, DrmSurface, PlaneDamageClips,
            exporter::gbm::GbmFramebufferExporter, gbm::GbmFramebuffer,
        },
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
    buffers::{ClientFramebufferCache, CpuDumbRing, CpuDumbSlot},
    connectors::DiscoveredConnector,
    cursor_hw::DrmHardwareCursor,
    formats::ScanoutFormatSelection,
    gamma::DrmGammaController,
    hdr::{DrmHdrController, HDR_MODESET_RETRY_BACKOFF, validator::SharedDrmValidatorSnapshot},
    input::KeyboardLedTracker,
    modes::mode_refresh_mhz,
    scanout_eval::{
        has_potential_direct_scanout_candidate_for_output, panel_belongs_to_output_drm,
    },
    vrr::{DrmVrrController, VrrEvaluationContext},
};
use crate::{
    backend::{
        damage::OutputDamageTracker,
        scene::{PooledRenderTarget, StageBSceneHost},
    },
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

/// Cached DRM framebuffer exported from a promoted shell overlay panel's DMA-BUF.
pub(super) struct CachedOverlayFb {
    pub(super) target_generation: u64,
    pub(super) fb: Arc<GbmFramebuffer>,
    pub(super) width: u32,
    pub(super) height: u32,
}

/// Active frame buffer ownership held while queued for or scanning out on the DRM CRTC.
pub(super) enum PresentedBuffer {
    CompositedGbm {
        _slot: Slot<GbmBuffer>,
    },
    CompositedDumb {
        slot_index: usize,
        _slot: Arc<CpuDumbSlot>,
    },
    DirectScanout {
        _fb: Arc<GbmFramebuffer>,
        _overlay_fbs: Vec<Arc<GbmFramebuffer>>,
        _held_buffer: Option<RendererBuffer>,
    },
}

/// Active or pending DRM CRTC frame bundling framebuffer lifetime ownership, optional atomic
/// `FB_DAMAGE_CLIPS` property blob ownership (destroyed automatically on [`Drop`]), and drained
/// `wp_presentation_feedback` callbacks.
pub(super) struct PresentedFrame {
    pub(super) broker_badge: Option<std::num::NonZeroU64>,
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
            broker_badge: None,
        }
    }

    pub(super) fn composited(
        buffer: PresentedBuffer,
        feedbacks: PendingPresentationFeedbacks,
        contents: crate::presentation::FrameContents,
        receipts: super::receipts::FrameReceipts,
        damage_clips: Option<PlaneDamageClips>,
        broker_badge: Option<std::num::NonZeroU64>,
    ) -> Self {
        Self {
            _damage_clips: damage_clips,
            broker_badge,
            ..Self::new(buffer, feedbacks, contents, receipts)
        }
    }

    pub(super) const fn dumb_slot_index(&self) -> Option<usize> {
        match &self.buffer {
            PresentedBuffer::CompositedDumb { slot_index, .. } => Some(*slot_index),
            PresentedBuffer::CompositedGbm { .. } | PresentedBuffer::DirectScanout { .. } => None,
        }
    }
}

/// Tracks the one-shot post-flip idle `wl_surface.frame` callback token for asynchronous tearing
/// Direct Scanout flips so the first post-flip idle callback dispatches immediately without
/// allowing repeated empty-damage loops to busy-spin at 100% CPU.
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

/// Maximum consecutive non-`EBUSY` KMS error escalations allowed per output slot before automatic
/// `ALLOW_MODESET` retries stop until a successful VBlank, session resume, or DPMS wake.
pub(super) const MAX_KMS_ERROR_ESCALATIONS: u32 = 3;

/// Per-slot bounded retry and backoff tracker for non-`EBUSY` KMS commit/page-flip escalations.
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

    /// Records a non-`EBUSY` KMS error and returns the exponential backoff delay when another
    /// `ALLOW_MODESET` retry should be armed, or `None` once the retry budget is exhausted.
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

    /// Clears escalation counters and pending HDR recovery state.
    pub(super) fn reset(&mut self) {
        self.attempts = 0;
        self.hdr_recovery_pending = false;
        self.exhausted = false;
    }
}

/// Mutable slot retry flags updated by [`escalate_modeset_flags_after_kms_error`].
pub(super) struct KmsModesetEscalationTarget<'a> {
    pub(super) hdr_enabled: bool,
    pub(super) first_frame: &'a mut bool,
    pub(super) hdr_needs_modeset_commit: &'a mut bool,
    pub(super) needs_redraw: &'a mut bool,
    pub(super) busy_retry_at: &'a mut Option<Instant>,
}

/// Applies bounded KMS error-escalation policy to a slot's modeset/retry flags.
///
/// Returns `true` when an `ALLOW_MODESET` retry was armed with backoff, or `false` when skipped
/// (inactive session / `DeviceInactive` / `EACCES`) or when the retry budget is exhausted
/// (clearing `first_frame`, `hdr_needs_modeset_commit`, `needs_redraw`, and `busy_retry_at` so
/// persistent KMS errors stop spinning at 10 Hz).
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

/// Per-output DRM/KMS runtime state owning its dedicated CRTC, `DrmSurface`, swapchains,
/// hardware cursor, VRR/CTM/gamma/content-type controllers, backdrop blur cache, damage tracker,
/// and VBlank pacing state.
pub(super) struct DrmOutputSlot {
    pub(super) output_id: OutputId,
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
    pub(super) gbm_swapchain: Swapchain<GbmAllocator<DrmDeviceFd>>,
    pub(super) scanout_swapchain: ScanoutSwapchain,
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
    /// Whether the currently queued KMS commit rendered a locked (blank or lock-surface) frame
    /// while `core.is_locked()`, promoted on `DrmEvent::VBlank` to
    /// `KylverState::mark_output_locked_frame_presented`.
    pub(super) session_lock_frame_pending: bool,
    pub(super) needs_redraw: bool,
    pub(super) first_frame: bool,
    pub(super) last_frame_direct_scanout: bool,
    pub(super) last_frame_async_flip: bool,
    pub(super) async_flip_idle_cb: DrmAsyncFlipIdleCbState,
    pub(super) last_direct_scanout_format: Option<ScanoutFormatModifier>,
    pub(super) rejected_async_flip_formats: HashSet<ScanoutFormatModifier>,
    pub(super) scanout_stats: DirectScanoutStats,
    pub(super) shader_ctm: Option<ColorTransformMatrix>,
    pub(super) has_ctm_color_override: bool,
    pub(super) last_night_light_sync: Option<(bool, u32)>,
    pub(super) hw_ctm_failure_logged: bool,
    pub(super) last_client_frame_cb: Instant,
    pub(super) pending_overlay_frame_dones: Vec<(PanelId, u32, u32)>,
    /// Most recently probed EDID HDR static capabilities for change detection during refreshes.
    pub(super) edid_hdr_caps: EdidHdrCapabilities,
    /// Connector HDR property controller (`Colorspace`, optional `"max bpc"`, `HDR_OUTPUT_METADATA`).
    pub(super) hdr: DrmHdrController,
    /// Whether this output slot is currently running in binary 10-bit PQ HDR mode.
    pub(super) hdr_enabled: bool,
    /// Lazily allocated linear optical BT.2020 `Rgba16Float` scene target owned on the slot so
    /// captures can borrow `&slot.hdr_scene_target` alongside `&mut rt.scene`.
    pub(super) hdr_scene_target: Option<PooledRenderTarget>,
    /// True when the next frame must execute the unified `PAGE_FLIP_EVENT | ALLOW_MODESET` commit.
    pub(super) hdr_needs_modeset_commit: bool,
    /// Target SDR mode awaiting post-commit `use_mode` convergence after an `HDR -> SDR` swap.
    pub(super) sync_sdr_pending_mode: Option<Mode>,
    /// Target HDR mode awaiting pre-commit SDR reset + `use_mode` sync at `!slot.vblank_pending`.
    pub(super) deferred_hdr_mode_sync: Option<Mode>,
    /// Bounded retry/backoff tracker for non-`EBUSY` KMS error escalations.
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
    pub(super) fn active_frame(&self, session_active: bool) -> Option<&PresentedFrame> {
        if !session_active || !self.is_active() || !self.surface_is_active() {
            return None;
        }
        self.current_frame.as_ref()
    }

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

    /// Returns `true` when this output slot is both logically enabled and powered on (not sleeping
    /// in DPMS off).
    pub(super) const fn is_active(&self) -> bool {
        self.enabled && !self.dpms_off
    }

    /// Returns `true` when this slot uses legacy (non-atomic) KMS or has been detached.
    pub(super) fn surface_is_legacy(&self) -> bool {
        self.drm_surface.as_ref().is_none_or(DrmSurface::is_legacy)
    }

    /// Returns `true` when the backing [`DrmSurface`] reports active scanout state.
    pub(super) fn surface_is_active(&self) -> bool {
        self.drm_surface.as_ref().is_some_and(DrmSurface::is_active)
    }

    /// Returns the primary plane handle of the backing [`DrmSurface`], if attached.
    pub(super) fn surface_plane(&self) -> Option<plane::Handle> {
        self.drm_surface.as_ref().map(DrmSurface::plane)
    }

    /// Returns `true` when a unified modeset commit is queued or (on SDR) Smithay reports a pending
    /// commit. Bypasses Smithay 0.7's stale `commit_pending()` bug across steady-state HDR frames.
    pub(super) fn has_pending_modeset_commit(&self) -> bool {
        self.hdr_needs_modeset_commit
            || (!self.hdr_enabled
                && self
                    .drm_surface
                    .as_ref()
                    .is_some_and(DrmSurface::commit_pending))
    }

    /// Clears per-frame asynchronous tearing state and disarms any pending post-flip idle callback
    /// token.
    pub(super) fn clear_async_flip_state(&mut self) {
        self.last_frame_async_flip = false;
        self.async_flip_idle_cb.reset();
    }

    /// Returns `true` when this DRM surface and primary plane can submit asynchronous tearing
    /// page flips.
    pub(super) fn async_flip_capable(&self, caps: DrmAsyncFlipCaps) -> bool {
        let is_legacy = self.surface_is_legacy();
        caps.supports_for_surface(is_legacy)
            && (is_legacy || self.primary_async_props.fb_id.is_some())
    }

    /// Computes post-invariant effective HDR display calibration for this slot.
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

    /// Returns `true` when output-level HDR shader processing or calibration override is active
    /// (calibration LUT, active calibration patch, global dimmer != `1.0`, explicit output peak
    /// clamp, or Night Light below `6500 K`).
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

    /// Returns this output's default SDR decode EOTF mode (used by PQ hardware cursor encoding).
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

    /// Discards any `wp_presentation_feedback` callbacks queued on the pending frame without
    /// releasing the pending framebuffer handle prematurely.
    pub(super) fn discard_pending_feedbacks(&mut self) {
        if let Some(frame) = self.pending_frame.as_mut() {
            let _ = frame.feedbacks.discard_in_place();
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
        let obscured_by_modal =
            state
                .shell
                .visible_panels_front_to_back()
                .into_iter()
                .any(|panel| {
                    panel.visible
                        && panel.role == PanelRole::Modal
                        && panel_belongs_to_output_drm(panel, state, scene_output)
                });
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

    /// Re-arms a bounded `ALLOW_MODESET` retry (and unified HDR modeset when in HDR) after a
    /// non-`EBUSY` KMS commit/page-flip rejection so a transient dropped CRTC state recovers
    /// without spinning indefinitely or immediately reverting HDR to SDR.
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

/// Tracks per-turn non-blocking `wgpu::Device::poll(wgpu::PollType::Poll)` maintenance state on
/// the DRM backend so completed submissions and deferred GPU resource drops are always reclaimed
/// promptly (including across VBlank -> idle transitions and when `VulkanFence` /
/// `ExportedFencePair` or zero explicit-sync batches are active) while never double-polling in
/// the same event-loop turn.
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

    /// Reclaims completed explicit-sync batches and guarantees one non-blocking
    /// `wgpu::Device::poll(wgpu::PollType::Poll)` when `!ctx.gpu_lost()`, without double-polling.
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

/// Per-source FD readiness flags populated by `calloop` callbacks during
/// `EventLoop::dispatch()` so the Stage B DRM loop only dispatches subsystems
/// whose file descriptors became readable (plus explicit state-driven fallbacks
/// such as active IPC I/O or due XWayland restart timers).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct DrmLoopReadiness {
    pub(super) listener: bool,
    pub(super) wayland: bool,
    pub(super) xwayland: bool,
    pub(super) ipc: bool,
}

impl DrmLoopReadiness {
    /// Returns an initial readiness set with every source marked ready so the
    /// first DRM event-loop iteration drains any startup connections/events.
    pub(super) const fn initial() -> Self {
        Self {
            listener: true,
            wayland: true,
            xwayland: true,
            ipc: true,
        }
    }

    /// Marks the Wayland listening socket FD as readable.
    pub(super) const fn mark_listener_ready(&mut self) {
        self.listener = true;
    }

    /// Marks the Wayland display poll FD as readable (or a newly accepted client pending).
    pub(super) const fn mark_wayland_ready(&mut self) {
        self.wayland = true;
    }

    /// Marks the XWayland `calloop` epoll FD as readable.
    pub(super) const fn mark_xwayland_ready(&mut self) {
        self.xwayland = true;
    }

    /// Marks the control IPC listener FD as readable.
    pub(super) const fn mark_ipc_ready(&mut self) {
        self.ipc = true;
    }

    /// Takes the accumulated readiness flags for the current turn and resets all
    /// flags to `false` for the next `EventLoop::dispatch()`.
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

    /// Returns `true` if the Wayland listening socket should be drained via `accept()`.
    pub(super) const fn should_accept_wayland(self) -> bool {
        self.listener
    }

    /// Returns `true` if connected Wayland clients should be dispatched (either
    /// because `wayland_poll_fd` fired or because new clients were accepted on
    /// this turn).
    pub(super) const fn should_dispatch_wayland(self, accepted_new_clients: bool) -> bool {
        self.wayland || accepted_new_clients
    }

    /// Returns `true` if `XWaylandHost::dispatch()` should run on this turn
    /// (FD readable, pending crash restart flag, or scheduled restart timer due).
    pub(super) const fn should_dispatch_xwayland(
        self,
        needs_restart: bool,
        restart_due: bool,
    ) -> bool {
        self.xwayland || needs_restart || restart_due
    }

    /// Returns `true` if `IpcServer::poll()` should run on this turn (listener
    /// FD readable or in-flight non-blocking reader/reply/writer I/O active).
    pub(super) const fn should_poll_ipc(self, has_active_io: bool) -> bool {
        self.ipc || has_active_io
    }
}

/// Manages a single one-shot `calloop::timer::Timer` armed for the earliest deferred output
/// late-latch render deadline (`next_vblank - render_margin`) across all active DRM outputs.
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
    pub(super) async_flip_caps: DrmAsyncFlipCaps,
    pub(super) frame_scheduling_mode_override: Option<FrameSchedulingMode>,
    pub(super) render_margin_us_override: Option<u32>,
    pub(super) late_latch_timer: LateLatchTimer,
    pub(super) crtc_to_output: HashMap<crtc::Handle, OutputId>,
    pub(super) overflow_connectors: BTreeMap<OutputId, DiscoveredConnector>,

    // Load-bearing drop order: `outputs` (each owning `scanout_swapchain`, `cpu_fallback`,
    // `backdrop_blur`, `drm_surface`, `gbm_swapchain`, `cpu_dumb_ring`, and `hw_cursor`),
    // `explicit_sync`, and `scene` hold Vulkan/`wgpu` and DRM/GBM resources, so they MUST be
    // declared BEFORE `panel_host`, `exporter`, `gbm`, `drm`, and `drm_fd`.
    pub(super) outputs: BTreeMap<OutputId, DrmOutputSlot>,
    pub(super) explicit_sync: ExplicitSyncPool,
    pub(super) pending_release_syncs: PendingReleaseSyncQueue,
    pub(super) wgpu_maintenance: DrmWgpuMaintenance,
    pub(super) loop_readiness: DrmLoopReadiness,
    pub(super) scene: StageBSceneHost,
    pub(super) panel_host: MemfdPanelHost,
    pub(super) exporter: GbmFramebufferExporter<DrmDeviceFd>,
    pub(super) client_fb_cache: ClientFramebufferCache<Arc<GbmFramebuffer>>,
    pub(super) overlay_fb_cache: HashMap<PanelId, CachedOverlayFb>,
    pub(super) gbm: GbmDevice<DrmDeviceFd>,
    pub(super) drm: DrmDevice,
    pub(super) drm_fd: DrmDeviceFd,
    pub(super) ipc_server: Option<IpcServer>,
    pub(super) dbus_bridge: DbusBridge,
    pub(super) logind: LogindBridge,
    pub(super) dpms: DpmsController,
    pub(super) lock_policy: DrmLockPowerPolicy,
    pub(super) power_button_action: PowerButtonAction,
    pub(super) last_core_dpms_on: bool,
    pub(super) locked_frame_submitted: bool,
    pub(super) consumed_ssd_buttons: HashSet<u32>,
    pub(super) session_active: bool,
    pub(super) last_inactive_frame_cb: Instant,
    /// Fallback recovery timer armed when `change_vt()` succeeds while active HDR slots were reset.
    pub(super) vt_switch_hdr_recovery_deadline: Option<Instant>,
    /// Last monotonic instant when user input triggered a full DRM connector re-probe because zero
    /// output slots were registered.
    pub(super) last_empty_output_reprobe: Option<Instant>,
    pub(super) clamshell_disabled_outputs: HashSet<String>,
    /// Shared live snapshot read by the installed synchronous `OutputConfigValidator`.
    pub(super) validator_snapshot: Option<SharedDrmValidatorSnapshot>,
}

impl DrmRuntime {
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
            .or_else(|| self.outputs.values().find(|s| s.enabled))
            .or_else(|| self.outputs.values().next())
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

/// Returns `true` when an active HDR slot must be suppressed while awaiting `PauseSession` after
/// `apply_pending_vt_switch` already reset connector HDR signaling to SDR.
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
