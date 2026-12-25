// SPDX-License-Identifier: MIT

//! Presentation clock/VBlank tracking, content types, DMA-BUF, explicit DRM syncobj, client buffer
//! tracking, and pending security context listeners on [`KylverState`].

use std::time::Duration;

use kylver_core::{OutputId, WindowId};
use kylver_gpu::{
    CaptureDmabufFormat, ClientBufferId, DrmFormatModifier, ScanoutFormatModifier,
    capture_dmabuf_formats_from_modifiers,
};
use kylver_protocol::automation::OutcomeStrength;
use smithay::{
    backend::{allocator::Format, drm::DrmDeviceFd},
    reexports::{
        wayland_protocols::wp::content_type::v1::server::wp_content_type_v1,
        wayland_server::{Client, Resource, protocol::wl_buffer},
    },
    wayland::{
        dmabuf::DmabufFeedback,
        drm_syncobj::{DrmSyncPointSource, DrmSyncobjState},
        presentation::PresentationState,
        security_context::{SecurityContext, SecurityContextListenerSource},
    },
};
use tracing::{debug, info, warn};

use crate::{
    presentation::{
        DrmVBlankSample, FrameContents, LastVBlankSample, OutcomeStrengthRejection,
        OutputPresentationEvidence, PixelEvidenceOrigin, PresentationEvidenceTracker,
        surface_content_type, validate_outcome_strength, validate_pixel_evidence,
    },
    security_context::{
        GuardedSecurityContextSource, MAX_SECURITY_CONTEXT_LISTENERS,
        MAX_SECURITY_CONTEXT_LISTENERS_PER_CLIENT,
    },
    syncobj::{SyncobjInitStatus, build_vulkan_dmabuf_feedback, evaluate_syncobj_readiness},
    xwayland::ManagedWindow,
};

use super::KylverState;

impl KylverState {
    /// Returns the POSIX clock identifier currently advertised by `wp_presentation`
    /// (`CLOCK_MONOTONIC` = `1` by default, or `CLOCK_REALTIME` = `0` on legacy DRM drivers).
    #[must_use]
    pub const fn presentation_clock_id(&self) -> u32 {
        self.presentation_clock_id
    }

    /// Updates the POSIX clock identifier advertised by `wp_presentation`, replacing the global if
    /// `clk_id` differs from the current clock ID (intended for DRM startup before Wayland clients
    /// connect).
    pub fn set_presentation_clock_id(&mut self, clk_id: u32) {
        if self.presentation_clock_id == clk_id {
            return;
        }
        let old_global = self.presentation_state.global();
        self.display_handle.remove_global::<Self>(old_global);
        self.presentation_clock_id = clk_id;
        self.presentation_state = PresentationState::new::<Self>(&self.display_handle, clk_id);
    }

    /// Records the latest presentation VBlank `(timestamp, sequence)` for `output_id`.
    pub fn record_output_vblank(
        &mut self,
        output_id: OutputId,
        timestamp: Duration,
        sequence: u64,
    ) {
        self.record_output_frame(
            output_id,
            LastVBlankSample {
                timestamp,
                sequence,
            },
            FrameContents::default(),
        );
    }

    pub(crate) fn record_output_frame(
        &mut self,
        output_id: OutputId,
        sample: LastVBlankSample,
        contents: FrameContents,
    ) -> FrameContents {
        let previous = self
            .last_output_vblanks
            .insert(output_id, (sample, contents));
        previous.map(|(_, contents)| contents).unwrap_or_default()
    }

    pub fn last_output_frame(
        &self,
        output_id: OutputId,
    ) -> Option<&(LastVBlankSample, FrameContents)> {
        self.last_output_vblanks.get(&output_id)
    }

    /// Returns the latest recorded VBlank timing sample for `output_id`, if any.
    #[must_use]
    pub fn last_output_vblank(&self, output_id: OutputId) -> Option<LastVBlankSample> {
        self.last_output_frame(output_id).map(|(sample, _)| *sample)
    }

    /// Removes any retained VBlank timing sample for a disconnected or removed output.
    pub fn clear_output_vblank(&mut self, output_id: OutputId) {
        self.last_output_vblanks.remove(&output_id);
        self.presentation_evidence.clear_output(output_id);
    }

    pub fn record_presentation_evidence(&mut self, evidence: OutputPresentationEvidence) -> bool {
        self.presentation_evidence.record(evidence)
    }

    pub fn record_drm_presentation(
        &mut self,
        output_id: OutputId,
        sample: DrmVBlankSample,
        contents: FrameContents,
    ) -> Option<OutputPresentationEvidence> {
        self.presentation_evidence
            .record_drm_vblank(output_id, sample, contents)
    }

    pub fn record_nested_presentation(
        &mut self,
        output_id: OutputId,
        contents: FrameContents,
    ) -> OutputPresentationEvidence {
        self.presentation_evidence
            .record_nested_composited(output_id, contents)
    }

    #[must_use]
    pub const fn presentation_evidence(&self) -> &PresentationEvidenceTracker {
        &self.presentation_evidence
    }

    pub fn validate_outcome_strength(
        &self,
        requested: OutcomeStrength,
    ) -> Result<(), OutcomeStrengthRejection> {
        validate_outcome_strength(self.max_outcome_strength, requested)
    }

    pub fn validate_pixel_evidence(
        &self,
        requested: OutcomeStrength,
    ) -> Result<(), OutcomeStrengthRejection> {
        if self.headless_mode {
            return crate::capture::reject_headless_placeholder_evidence(
                self.max_outcome_strength,
                requested,
            );
        }
        let origin = if self.max_outcome_strength == Some(OutcomeStrength::Presented) {
            PixelEvidenceOrigin::PresentedFrame
        } else {
            PixelEvidenceOrigin::CompositedFrame
        };
        validate_pixel_evidence(origin, self.max_outcome_strength, requested)
    }

    #[must_use]
    pub fn window_surface_commit_seq(&self, window_id: WindowId) -> Option<u64> {
        let surface = self.windows.get(&window_id)?.wl_surface()?;
        Some(super::surface_content_commit_seq(&surface))
    }

    /// Returns the committed `wp_content_type_v1::Type` of the active fullscreen surface on
    /// `output_id`, or [`wp_content_type_v1::Type::None`] when the session is locked or no
    /// fullscreen window is visible on `output_id`.
    #[must_use]
    pub fn active_fullscreen_content_type(&self, output_id: OutputId) -> wp_content_type_v1::Type {
        if self.core.is_locked() {
            return wp_content_type_v1::Type::None;
        }
        self.core
            .windows_back_to_front_on_output(output_id)
            .into_iter()
            .rev()
            .find(|w| w.fullscreen)
            .and_then(|w| self.windows.get(&w.id))
            .and_then(ManagedWindow::wl_surface)
            .map_or(wp_content_type_v1::Type::None, |wl| {
                surface_content_type(&wl)
            })
    }

    /// Returns the committed `wp_content_type_v1::Type` of the active fullscreen or focused
    /// visible surface on `output_id`, or [`wp_content_type_v1::Type::None`] when locked or unset.
    #[must_use]
    pub fn active_output_content_type(&self, output_id: OutputId) -> wp_content_type_v1::Type {
        if self.core.is_locked() {
            return wp_content_type_v1::Type::None;
        }
        let visible = self.core.windows_back_to_front_on_output(output_id);
        let target_id = visible
            .iter()
            .rev()
            .find(|w| w.fullscreen)
            .map(|w| w.id)
            .or_else(|| {
                self.core
                    .focused_window()
                    .filter(|fid| visible.iter().any(|w| w.id == *fid))
            });
        target_id
            .and_then(|id| self.windows.get(&id))
            .and_then(ManagedWindow::wl_surface)
            .map_or(wp_content_type_v1::Type::None, |wl| {
                surface_content_type(&wl)
            })
    }

    /// Advertises `zwp_linux_dmabuf_v1` for GPU-accelerated Wayland clients, destroying any
    /// previously advertised global first so clients never see duplicate globals.
    pub fn init_dmabuf(
        &mut self,
        formats: impl IntoIterator<Item = Format>,
        default_feedback: Option<&DmabufFeedback>,
    ) {
        if let Some(prev) = self.dmabuf_global.take() {
            self.dmabuf_state
                .destroy_global::<Self>(&self.display_handle, prev);
        }
        let global = if let Some(feedback) = default_feedback {
            self.dmabuf_state
                .create_global_with_default_feedback::<Self>(&self.display_handle, feedback)
        } else {
            self.dmabuf_state
                .create_global::<Self>(&self.display_handle, formats)
        };
        self.dmabuf_global = Some(global);
    }

    /// Advertises `zwp_linux_dmabuf_v1` directly from Vulkan-probed [`DrmFormatModifier`] pairs
    /// (`VulkanHostContext::drm_format_modifiers()`), optionally attaching a `SCANOUT` preference
    /// tranche from KMS primary-plane formats when `main_device_rdev` is available.
    ///
    /// Gracefully skips advertisement (and destroys any previously advertised global, e.g. on
    /// software fallback after `GPU_LOST`) and returns `false` when `modifiers` yields no
    /// sampleable formats.
    pub fn init_dmabuf_from_vulkan(
        &mut self,
        modifiers: &[DrmFormatModifier],
        scanout_formats: Option<&[ScanoutFormatModifier]>,
        main_device_rdev: Option<u64>,
    ) -> bool {
        let (formats, feedback) =
            build_vulkan_dmabuf_feedback(modifiers, scanout_formats, main_device_rdev);
        self.capture_dmabuf_formats =
            capture_dmabuf_formats_from_modifiers(modifiers, !modifiers.is_empty());
        if formats.is_empty() {
            self.capture_dmabuf_formats.clear();
            self.capture_dmabuf_dev_t = None;
            if let Some(prev) = self.dmabuf_global.take() {
                self.dmabuf_state
                    .destroy_global::<Self>(&self.display_handle, prev);
            }
            debug!("skipping zwp_linux_dmabuf_v1 advertisement: no sampleable Vulkan formats");
            return false;
        }
        self.capture_dmabuf_dev_t = main_device_rdev;
        info!(
            format_count = formats.len(),
            capture_dmabuf_format_count = self.capture_dmabuf_formats.len(),
            has_feedback = feedback.is_some(),
            has_scanout_hints = scanout_formats.is_some_and(|s| !s.is_empty()),
            "advertising Vulkan-driven zwp_linux_dmabuf_v1"
        );
        self.init_dmabuf(formats, feedback.as_ref());
        true
    }

    /// Returns `true` if `zwp_linux_dmabuf_v1` is currently advertised.
    #[must_use]
    pub const fn has_dmabuf(&self) -> bool {
        self.dmabuf_global.is_some()
    }

    /// Returns the renderable 8-bit Linux DRM `(fourcc, modifiers)` formats supported for zero-copy
    /// GPU-to-DMA-BUF screen capture (`zwlr_screencopy_v1` v3 and `ext-image-copy-capture-v1`).
    ///
    /// Empty on software Vulkan (`llvmpipe`) and headless fallback contexts.
    #[must_use]
    pub fn capture_dmabuf_formats(&self) -> &[CaptureDmabufFormat] {
        &self.capture_dmabuf_formats
    }

    /// Replaces the advertised zero-copy GPU-to-DMA-BUF capture format list (typically populated
    /// from [`kylver_gpu::VulkanHostContext::capture_dmabuf_formats`]).
    pub fn set_capture_dmabuf_formats(&mut self, formats: Vec<CaptureDmabufFormat>) {
        self.capture_dmabuf_formats = formats;
    }

    /// Returns the DRM primary/render node `dev_t` advertised via
    /// `ext_image_copy_capture_session_v1::dmabuf_device` when zero-copy DMA-BUF capture is
    /// available.
    #[must_use]
    pub const fn capture_dmabuf_dev_t(&self) -> Option<u64> {
        self.capture_dmabuf_dev_t
    }

    /// Sets the DRM primary/render node `dev_t` advertised via
    /// `ext_image_copy_capture_session_v1::dmabuf_device`.
    pub const fn set_capture_dmabuf_dev_t(&mut self, dev_t: Option<u64>) {
        self.capture_dmabuf_dev_t = dev_t;
    }

    /// Advertises `wp_linux_drm_syncobj_manager_v1` when both the Vulkan device supports explicit
    /// sync (`VulkanHostContext::supports_explicit_sync()`) and `drm_node_fd` supports kernel
    /// `syncobj_eventfd`.
    ///
    /// Gracefully skips advertisement on headless runs, software Vulkan (`llvmpipe`), or missing
    /// DRM node FDs without failing compositor startup.
    pub fn init_drm_syncobj(
        &mut self,
        drm_node_fd: Option<DrmDeviceFd>,
        supports_explicit_sync: bool,
    ) -> SyncobjInitStatus {
        let status = evaluate_syncobj_readiness(
            drm_node_fd.as_ref(),
            supports_explicit_sync,
            self.drm_syncobj_state.is_some(),
        );
        if status == SyncobjInitStatus::Advertised
            && let Some(fd) = drm_node_fd
        {
            self.drm_syncobj_state = Some(DrmSyncobjState::new::<Self>(&self.display_handle, fd));
            info!("advertised wp_linux_drm_syncobj_manager_v1 explicit sync global");
        } else {
            debug!(
                ?status,
                "skipping wp_linux_drm_syncobj_manager_v1 advertisement"
            );
        }
        status
    }

    /// Updates the DRM import device used by an active `wp_linux_drm_syncobj_manager_v1` global
    /// (for example after DRM session resume or GPU reset). Returns `true` if updated.
    pub fn update_drm_syncobj_device(&mut self, drm_node_fd: DrmDeviceFd) -> bool {
        if let Some(state) = self.drm_syncobj_state.as_mut() {
            state.update_device(drm_node_fd);
            true
        } else {
            false
        }
    }

    /// Returns `true` if `wp_linux_drm_syncobj_manager_v1` is currently advertised.
    #[must_use]
    pub const fn has_drm_syncobj(&self) -> bool {
        self.drm_syncobj_state.is_some()
    }

    /// Returns the stable, monotonically allocated [`ClientBufferId`] for a live `wl_buffer`,
    /// assigning a new ID if this buffer has not been tracked yet.
    ///
    /// Dead buffers (`!buffer.is_alive()`) are never inserted into the live tracking map so
    /// stale references can never leak entries after `buffer_destroyed` has already fired.
    pub fn client_buffer_id(&mut self, buffer: &wl_buffer::WlBuffer) -> ClientBufferId {
        let object_id = buffer.id();
        if let Some(&existing) = self.buffer_ids.get(&object_id) {
            return existing;
        }
        let assigned = ClientBufferId(self.next_client_buffer_id);
        self.next_client_buffer_id = self.next_client_buffer_id.wrapping_add(1).max(1);
        // Never collide with `StageBSceneHost`'s reserved internal texture sentinels (`u64::MAX - 16..=u64::MAX`).
        if self.next_client_buffer_id >= u64::MAX - 16 {
            self.next_client_buffer_id = 1;
        }
        if buffer.is_alive() {
            self.buffer_ids.insert(object_id, assigned);
        }
        assigned
    }

    /// Pure read-only lookup for an already-tracked `wl_buffer`'s [`ClientBufferId`] (assigned
    /// eagerly on `wl_surface::commit` or via [`Self::client_buffer_id`]).
    #[must_use]
    pub fn lookup_client_buffer_id(&self, buffer: &wl_buffer::WlBuffer) -> Option<ClientBufferId> {
        self.buffer_ids.get(&buffer.id()).copied()
    }

    /// Drains and returns all [`ClientBufferId`]s whose backing `wl_buffer` objects were destroyed
    /// since the previous call, ready for `DmabufImportCache::evict` / `ShmTextureCache::evict`.
    pub fn take_evicted_client_buffers(&mut self) -> Vec<ClientBufferId> {
        std::mem::take(&mut self.evicted_client_buffers)
    }

    /// Returns the number of currently live tracked `wl_buffer` identities.
    #[must_use]
    pub fn tracked_client_buffer_count(&self) -> usize {
        self.buffer_ids.len()
    }

    /// Drains any explicit-sync acquire-point event sources queued by surface pre-commit hooks so
    /// the active `calloop` event loop can register them and unblock transactions on signal.
    pub fn take_pending_syncobj_sources(&mut self) -> Vec<(Client, DrmSyncPointSource)> {
        std::mem::take(&mut self.pending_syncobj_sources)
    }

    /// Queues a `wp_security_context_v1` listener source created by a non-sandboxed Wayland client
    /// for registration on the active backend event loop, enforcing global and per-client caps.
    pub(crate) fn queue_security_context(
        &mut self,
        source: SecurityContextListenerSource,
        context: SecurityContext,
    ) {
        let Some(slot) = self
            .security_context_registry
            .try_acquire(context.creator_client_id.clone())
        else {
            warn!(
                sandbox_engine = ?context.sandbox_engine,
                app_id = ?context.app_id,
                instance_id = ?context.instance_id,
                creator_client_id = ?context.creator_client_id,
                total_active = self.security_context_registry.active_count(),
                client_active = self
                    .security_context_registry
                    .client_count(&context.creator_client_id),
                max_total = MAX_SECURITY_CONTEXT_LISTENERS,
                max_per_client = MAX_SECURITY_CONTEXT_LISTENERS_PER_CLIENT,
                "rejecting wp_security_context_v1 listener: cap exceeded"
            );
            drop(source);
            return;
        };
        debug!(
            sandbox_engine = ?context.sandbox_engine,
            app_id = ?context.app_id,
            instance_id = ?context.instance_id,
            creator_client_id = ?context.creator_client_id,
            "queued wp_security_context_v1 listener"
        );
        self.pending_security_contexts
            .push(GuardedSecurityContextSource::new(source, context, slot));
    }

    /// Drains all queued error-isolated `wp_security_context_v1` listener sources so the active
    /// backend (`drm`, `nested`, or `headless`) can register them and accept sandboxed clients.
    pub fn take_pending_security_contexts(&mut self) -> Vec<GuardedSecurityContextSource> {
        std::mem::take(&mut self.pending_security_contexts)
    }
}
