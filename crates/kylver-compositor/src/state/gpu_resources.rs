// SPDX-License-Identifier: MIT

use std::{collections::HashSet, time::Duration};

use kylver_core::{DmabufFormatPair, OutputId, WindowId};
use kylver_gpu::{
    CaptureDmabufFormat, CaptureFormatModifier, ClientBufferId, DrmFormatModifier,
    ScanoutFormatModifier, capture_dmabuf_formats_from_modifiers,
    capture_dmabuf_formats_from_storage_modifiers,
};
use kylver_protocol::automation::OutcomeStrength;
use smithay::{
    backend::{
        allocator::{Format, Fourcc, Modifier},
        drm::DrmDeviceFd,
    },
    reexports::{
        wayland_protocols::wp::content_type::v1::server::wp_content_type_v1,
        wayland_server::{Client, Resource, protocol::wl_buffer},
    },
    wayland::{
        dmabuf::{DmabufFeedback, DmabufFeedbackBuilder},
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
    syncobj::{
        SyncobjInitStatus, build_vulkan_dmabuf_feedback, default_feedback_fourccs,
        dmabuf_formats_to_pairs, evaluate_syncobj_readiness,
    },
    xwayland::ManagedWindow,
};

use super::KylverState;

fn extend_with_capture_formats(
    formats: &mut Vec<Format>,
    capture_formats: &[CaptureDmabufFormat],
) -> bool {
    let mut added = false;
    for entry in capture_formats {
        if !kylver_gpu::is_planar_capture_fourcc(entry.fourcc) {
            continue;
        }
        let Ok(code) = Fourcc::try_from(entry.fourcc) else {
            continue;
        };
        for &modifier in &entry.modifiers {
            let fmt = Format {
                code,
                modifier: Modifier::from(modifier),
            };
            if !formats.contains(&fmt) {
                formats.push(fmt);
                added = true;
            }
        }
    }
    added
}

fn build_import_feedback_with_capture(
    rdev: u64,
    app_formats: &[Format],
    capture_formats: &[CaptureDmabufFormat],
) -> Option<DmabufFeedback> {
    let mut import_formats = app_formats.to_vec();
    if !extend_with_capture_formats(&mut import_formats, capture_formats) {
        return None;
    }
    DmabufFeedbackBuilder::new(rdev, import_formats)
        .build()
        .map_err(|err| {
            warn!(
                error = %err,
                "failed to build capture-extended zwp_linux_dmabuf_v1 import table"
            );
        })
        .ok()
}

impl KylverState {
    #[must_use]
    pub const fn presentation_clock_id(&self) -> u32 {
        self.presentation_clock_id
    }

    pub fn set_presentation_clock_id(&mut self, clk_id: u32) {
        if self.presentation_clock_id == clk_id {
            return;
        }
        let old_global = self.presentation_state.global();
        self.display_handle.remove_global::<Self>(old_global);
        self.presentation_clock_id = clk_id;
        self.presentation_state = PresentationState::new::<Self>(&self.display_handle, clk_id);
    }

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

    #[must_use]
    pub fn last_output_vblank(&self, output_id: OutputId) -> Option<LastVBlankSample> {
        self.last_output_frame(output_id).map(|(sample, _)| *sample)
    }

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

    pub fn init_dmabuf(
        &mut self,
        formats: impl IntoIterator<Item = Format>,
        default_feedback: Option<&DmabufFeedback>,
    ) {
        let mut formats: Vec<Format> = formats.into_iter().collect();
        if let Some(prev) = self.dmabuf_global.take() {
            self.dmabuf_state
                .destroy_global::<Self>(&self.display_handle, prev);
        }
        let global = if let Some(feedback) = default_feedback {
            // Smithay 0.7 validates create_immed against global_data.formats built from the initial
            // feedback's main tranche, while set_default_feedback swaps only the feedback sent to v4+
            // clients so capture-only planar formats stay out of app default feedback.
            let import_feedback = self.capture_dmabuf_dev_t.and_then(|rdev| {
                build_import_feedback_with_capture(rdev, &formats, &self.capture_dmabuf_formats)
            });
            let initial = import_feedback.as_ref().unwrap_or(feedback);
            let global = self
                .dmabuf_state
                .create_global_with_default_feedback::<Self>(&self.display_handle, initial);
            if import_feedback.is_some() {
                self.dmabuf_state.set_default_feedback(&global, feedback);
            }
            global
        } else {
            extend_with_capture_formats(&mut formats, &self.capture_dmabuf_formats);
            self.dmabuf_state
                .create_global::<Self>(&self.display_handle, formats)
        };
        self.dmabuf_global = Some(global);
    }

    pub fn init_dmabuf_from_vulkan(
        &mut self,
        modifiers: &[DrmFormatModifier],
        scanout_formats: Option<&[ScanoutFormatModifier]>,
        main_device_rdev: Option<u64>,
    ) -> bool {
        self.init_dmabuf_from_vulkan_with_capture(modifiers, &[], scanout_formats, main_device_rdev)
    }

    pub fn init_dmabuf_from_vulkan_with_capture(
        &mut self,
        modifiers: &[DrmFormatModifier],
        capture_modifiers: &[CaptureFormatModifier],
        scanout_formats: Option<&[ScanoutFormatModifier]>,
        main_device_rdev: Option<u64>,
    ) -> bool {
        let (formats, feedback) =
            build_vulkan_dmabuf_feedback(modifiers, scanout_formats, main_device_rdev);
        self.capture_dmabuf_formats = if capture_modifiers.is_empty() {
            capture_dmabuf_formats_from_modifiers(modifiers, !modifiers.is_empty())
        } else {
            capture_dmabuf_formats_from_storage_modifiers(capture_modifiers, true, None)
        };
        if formats.is_empty() {
            self.capture_dmabuf_formats.clear();
            self.capture_dmabuf_dev_t = None;
            self.default_dmabuf_feedback = None;
            self.default_dmabuf_fourccs.clear();
            self.render_sampleable_formats.clear();
            if let Some(prev) = self.dmabuf_global.take() {
                self.dmabuf_state
                    .destroy_global::<Self>(&self.display_handle, prev);
            }
            debug!("skipping zwp_linux_dmabuf_v1 advertisement: no sampleable Vulkan formats");
            return false;
        }
        self.default_dmabuf_fourccs = default_feedback_fourccs(&formats);
        self.render_sampleable_formats = dmabuf_formats_to_pairs(&formats);
        self.default_dmabuf_feedback = feedback.clone();
        self.dmabuf_formats_gen = self.dmabuf_formats_gen.wrapping_add(1).max(1);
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

    #[must_use]
    pub fn capture_dmabuf_format_allowed_for_import(&self, fourcc: u32, modifier: u64) -> bool {
        self.capture_dmabuf_formats.iter().any(|entry| {
            entry.fourcc == fourcc
                && (entry.modifiers.is_empty() || entry.modifiers.contains(&modifier))
        })
    }

    #[must_use]
    pub const fn default_dmabuf_feedback(&self) -> Option<&DmabufFeedback> {
        self.default_dmabuf_feedback.as_ref()
    }

    #[must_use]
    pub const fn default_dmabuf_fourccs(&self) -> &HashSet<u32> {
        &self.default_dmabuf_fourccs
    }

    #[must_use]
    pub fn render_sampleable_formats(&self) -> &[DmabufFormatPair] {
        &self.render_sampleable_formats
    }

    #[must_use]
    pub fn allowed_secondary_scanout_formats(&self) -> &[ScanoutFormatModifier] {
        &self.allowed_secondary_scanout_formats
    }

    #[must_use]
    pub const fn dmabuf_formats_gen(&self) -> u64 {
        self.dmabuf_formats_gen
    }

    pub fn set_allowed_secondary_scanout_formats(&mut self, formats: Vec<ScanoutFormatModifier>) {
        if self.allowed_secondary_scanout_formats != formats {
            self.allowed_secondary_scanout_formats = formats;
            self.dmabuf_formats_gen = self.dmabuf_formats_gen.wrapping_add(1).max(1);
        }
    }

    pub fn set_dmabuf_validation_sets(
        &mut self,
        render_sampleable: Vec<DmabufFormatPair>,
        secondary_scanout: Vec<ScanoutFormatModifier>,
    ) {
        self.render_sampleable_formats = render_sampleable;
        self.allowed_secondary_scanout_formats = secondary_scanout;
        self.dmabuf_formats_gen = self.dmabuf_formats_gen.wrapping_add(1).max(1);
    }

    #[must_use]
    pub const fn has_dmabuf(&self) -> bool {
        self.dmabuf_global.is_some()
    }

    #[must_use]
    pub fn capture_dmabuf_formats(&self) -> &[CaptureDmabufFormat] {
        &self.capture_dmabuf_formats
    }

    pub fn set_capture_dmabuf_formats(&mut self, formats: Vec<CaptureDmabufFormat>) {
        self.capture_dmabuf_formats = formats;
    }

    #[must_use]
    pub const fn capture_dmabuf_dev_t(&self) -> Option<u64> {
        self.capture_dmabuf_dev_t
    }

    pub const fn set_capture_dmabuf_dev_t(&mut self, dev_t: Option<u64>) {
        self.capture_dmabuf_dev_t = dev_t;
    }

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

    pub fn update_drm_syncobj_device(&mut self, drm_node_fd: DrmDeviceFd) -> bool {
        if let Some(state) = self.drm_syncobj_state.as_mut() {
            state.update_device(drm_node_fd);
            true
        } else {
            false
        }
    }

    #[must_use]
    pub const fn has_drm_syncobj(&self) -> bool {
        self.drm_syncobj_state.is_some()
    }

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

    #[must_use]
    pub fn lookup_client_buffer_id(&self, buffer: &wl_buffer::WlBuffer) -> Option<ClientBufferId> {
        self.buffer_ids.get(&buffer.id()).copied()
    }

    pub fn take_evicted_client_buffers(&mut self) -> Vec<ClientBufferId> {
        std::mem::take(&mut self.evicted_client_buffers)
    }

    pub fn take_evicted_foreign_copy_windows(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.evicted_foreign_copy_windows)
    }

    #[must_use]
    pub fn tracked_client_buffer_count(&self) -> usize {
        self.buffer_ids.len()
    }

    pub fn take_pending_syncobj_sources(&mut self) -> Vec<(Client, DrmSyncPointSource)> {
        std::mem::take(&mut self.pending_syncobj_sources)
    }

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

    pub fn take_pending_security_contexts(&mut self) -> Vec<GuardedSecurityContextSource> {
        std::mem::take(&mut self.pending_security_contexts)
    }
}
