// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    os::fd::{AsFd, OwnedFd},
    sync::Arc,
    time::Duration,
};

use kylver_core::OutputId;
use kylver_gpu::{
    AsyncDmabufBlitSubmission, CaptureContextSubmission, CaptureSourceSurface, DmabufPlaneDesc,
    ExplicitSyncPool, ExportedHdrSceneSlot, PhysicalRect, ScanoutDmabufDesc, ScanoutSlot, wgpu,
};
use smithay::{
    backend::allocator::{Buffer as AllocatorBuffer, Slot, dmabuf::Dmabuf, gbm::GbmBuffer},
    reexports::{
        rustix::io::fcntl_dupfd_cloexec,
        wayland_protocols::ext::image_copy_capture::v1::server::ext_image_copy_capture_frame_v1::{
            ExtImageCopyCaptureFrameV1, FailureReason,
        },
        wayland_server::{Resource, protocol::wl_output},
    },
};
use tracing::{debug, warn};

use super::{
    ImageCopyCaptureManager, ImageCopyFrameId, ImageCopySessionId, SessionDamage,
    buffer::validate_dmabuf_constraints,
    copy::{
        PendingCopy, RenderPass, emit_frame_ready, mark_session_delivered,
        presentation_timestamp_for_output,
    },
    output_transform_to_wl, union_session_and_client_damage,
};
use crate::{
    backend::scene::{CaptureRequest, SceneCaptureTarget, StageBRenderOptions},
    state::KylverState,
    syncobj::{
        DMA_BUF_SYNC_WRITE, DmabufSyncFileExport, export_dmabuf_planes_sync_file,
        import_dmabuf_planes_sync_file, poll_fd_ready,
    },
};

pub const MAX_PINNED_SLOTS_PER_OUTPUT: usize = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AsyncDmabufJobId(pub u64);

#[derive(Debug)]
pub enum AsyncCaptureSubmission {
    Wgpu(AsyncDmabufBlitSubmission),
    CaptureContext(CaptureContextSubmission),
}

impl AsyncCaptureSubmission {
    #[must_use]
    pub const fn release_sync_fd(&self) -> Option<&OwnedFd> {
        match self {
            Self::Wgpu(sub) => sub.release_sync_fd.as_ref(),
            Self::CaptureContext(sub) => sub.release_sync_fd.as_ref(),
        }
    }

    pub fn take_release_sync_fd(&mut self) -> Option<OwnedFd> {
        match self {
            Self::Wgpu(sub) => sub.release_sync_fd.take(),
            Self::CaptureContext(sub) => sub.release_sync_fd.take(),
        }
    }

    #[must_use]
    pub const fn wgpu_submission(&self) -> Option<&wgpu::SubmissionIndex> {
        match self {
            Self::Wgpu(sub) => sub.submission.as_ref(),
            Self::CaptureContext(_) => None,
        }
    }
}

enum PinnedCaptureSource {
    Scanout {
        scanout_slot: Arc<ScanoutSlot>,
        _gbm_slot: Arc<Slot<GbmBuffer>>,
    },
    HdrScene(Arc<ExportedHdrSceneSlot>),
}

pub struct CaptureSourcePin {
    output_id: OutputId,
    slot_key: u64,
    source: PinnedCaptureSource,
}

impl std::fmt::Debug for CaptureSourcePin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CaptureSourcePin")
            .field("output_id", &self.output_id)
            .field("slot_key", &self.slot_key)
            .finish_non_exhaustive()
    }
}

impl CaptureSourcePin {
    #[must_use]
    pub const fn new(
        output_id: OutputId,
        slot_key: u64,
        scanout_slot: Arc<ScanoutSlot>,
        gbm_slot: Arc<Slot<GbmBuffer>>,
    ) -> Self {
        Self {
            output_id,
            slot_key,
            source: PinnedCaptureSource::Scanout {
                scanout_slot,
                _gbm_slot: gbm_slot,
            },
        }
    }

    #[must_use]
    pub const fn new_hdr(
        output_id: OutputId,
        slot_key: u64,
        hdr_slot: Arc<ExportedHdrSceneSlot>,
    ) -> Self {
        Self {
            output_id,
            slot_key,
            source: PinnedCaptureSource::HdrScene(hdr_slot),
        }
    }

    #[must_use]
    pub const fn output_id(&self) -> OutputId {
        self.output_id
    }

    #[must_use]
    pub const fn slot_key(&self) -> u64 {
        self.slot_key
    }

    #[must_use]
    pub const fn scanout_slot(&self) -> Option<&Arc<ScanoutSlot>> {
        match &self.source {
            PinnedCaptureSource::Scanout { scanout_slot, .. } => Some(scanout_slot),
            PinnedCaptureSource::HdrScene(_) => None,
        }
    }

    #[must_use]
    pub const fn hdr_slot(&self) -> Option<&Arc<ExportedHdrSceneSlot>> {
        match &self.source {
            PinnedCaptureSource::Scanout { .. } => None,
            PinnedCaptureSource::HdrScene(slot) => Some(slot),
        }
    }

    #[must_use]
    pub fn duplicate(&self) -> Self {
        let source = match &self.source {
            PinnedCaptureSource::Scanout {
                scanout_slot,
                _gbm_slot,
            } => PinnedCaptureSource::Scanout {
                scanout_slot: Arc::clone(scanout_slot),
                _gbm_slot: Arc::clone(_gbm_slot),
            },
            PinnedCaptureSource::HdrScene(slot) => PinnedCaptureSource::HdrScene(Arc::clone(slot)),
        };
        Self {
            output_id: self.output_id,
            slot_key: self.slot_key,
            source,
        }
    }
}

#[derive(Debug, Default)]
pub struct OutputSlotPinRegistry {
    entries: HashMap<OutputId, HashMap<u64, usize>>,
}

impl OutputSlotPinRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }

    #[must_use]
    pub fn pinned_distinct_slots_for_output(&self, output_id: OutputId) -> usize {
        self.entries.get(&output_id).map_or(0, HashMap::len)
    }

    #[must_use]
    pub fn is_slot_pinned(&self, output_id: OutputId, slot_key: u64) -> bool {
        self.entries
            .get(&output_id)
            .is_some_and(|slots| slots.contains_key(&slot_key))
    }

    #[must_use]
    pub fn can_accept_new_pin(&self, output_id: OutputId) -> bool {
        self.pinned_distinct_slots_for_output(output_id) < MAX_PINNED_SLOTS_PER_OUTPUT
    }

    #[must_use]
    pub fn can_pin_slot(&self, output_id: OutputId, slot_key: u64) -> bool {
        self.is_slot_pinned(output_id, slot_key) || self.can_accept_new_pin(output_id)
    }

    pub fn pin_slot(&mut self, output_id: OutputId, slot_key: u64) -> bool {
        if !self.can_pin_slot(output_id, slot_key) {
            return false;
        }
        let slots = self.entries.entry(output_id).or_default();
        let count = slots.entry(slot_key).or_insert(0);
        *count = count.saturating_add(1);
        true
    }

    pub fn release_slot(&mut self, output_id: OutputId, slot_key: u64) {
        let remove_output = if let Some(slots) = self.entries.get_mut(&output_id) {
            if let Some(count) = slots.get_mut(&slot_key) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    slots.remove(&slot_key);
                }
            }
            slots.is_empty()
        } else {
            false
        };
        if remove_output {
            self.entries.remove(&output_id);
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[derive(Default)]
pub struct AsyncCaptureContext<'a> {
    pub explicit_sync: Option<&'a mut ExplicitSyncPool>,
    pub source_surface: Option<CaptureSourceSurface<'a>>,
    pub source_pin: Option<CaptureSourcePin>,
    pub pinned_slots: Option<&'a mut OutputSlotPinRegistry>,
    pub skip_outputs: Option<&'a std::collections::HashSet<OutputId>>,
}

#[derive(Debug)]
pub struct PendingDstFenceWait {
    pub frame_id: ImageCopyFrameId,
    pub output_id: OutputId,
    pub fence_fd: OwnedFd,
}

#[derive(Debug)]
pub struct PendingAsyncDmabufFrame {
    pub job_id: AsyncDmabufJobId,
    pub frame_id: ImageCopyFrameId,
    pub resource: ExtImageCopyCaptureFrameV1,
    pub session_id: ImageCopySessionId,
    pub output_id: OutputId,
    pub size: (u32, u32),
    pub transform: wl_output::Transform,
    pub timestamp: Duration,
    pub is_sync_fd_backed: bool,
    pub cancelled: bool,
    pub source_pin: Option<CaptureSourcePin>,
    pub submitted_damage: SessionDamage,
    pub damage_rects: Vec<PhysicalRect>,
    pub submission: AsyncCaptureSubmission,
}

enum DstFenceCheck {
    Ready,
    Waiting(OwnedFd),
    Failed,
}

fn check_dst_dmabuf_write_fence(dmabuf: &Dmabuf) -> DstFenceCheck {
    let plane_fds: Vec<_> = dmabuf.handles().collect();
    match export_dmabuf_planes_sync_file(&plane_fds, DMA_BUF_SYNC_WRITE) {
        Ok(DmabufSyncFileExport::SyncFile(fence_fd)) => {
            match poll_fd_ready(fence_fd.as_fd(), Some(0)) {
                Ok(true) => DstFenceCheck::Ready,
                Ok(false) => DstFenceCheck::Waiting(fence_fd),
                Err(err) => {
                    warn!(
                        error = %err,
                        "failed polling destination DMA-BUF write fence before capture submit"
                    );
                    DstFenceCheck::Failed
                }
            }
        }
        Ok(DmabufSyncFileExport::Signaled | DmabufSyncFileExport::Unsupported) => {
            DstFenceCheck::Ready
        }
        Err(err) => {
            warn!(
                error = %err,
                "DMA_BUF_IOCTL_EXPORT_SYNC_FILE failed on capture destination; proceeding without fence wait"
            );
            DstFenceCheck::Ready
        }
    }
}

fn attach_release_sync_fd_to_dst_dmabuf(dmabuf: &Dmabuf, sync_fd: &OwnedFd) {
    let plane_fds: Vec<_> = dmabuf.handles().collect();
    if let Err(err) =
        import_dmabuf_planes_sync_file(&plane_fds, sync_fd.as_fd(), DMA_BUF_SYNC_WRITE)
    {
        warn!(
            error = %err,
            "failed to attach capture release sync_file to destination DMA-BUF"
        );
    }
}

fn restore_pending_frame(
    state: &mut KylverState,
    frame_id: ImageCopyFrameId,
    copy: &PendingCopy,
    waiting_on_dst_fence: bool,
) {
    state
        .image_capture
        .restore_session_damage(copy.session_id, &copy.submitted_damage);
    if let Some(frame) = state.image_capture.frames.get_mut(&frame_id) {
        frame.pending_capture = true;
        frame.completed = false;
        frame.waiting_on_dst_fence = waiting_on_dst_fence;
        frame.attached_buffer = Some(copy.buffer.clone());
        frame.damage_rects = copy.client_damage_rects.clone();
        frame.submitted_damage = if waiting_on_dst_fence {
            copy.submitted_damage.clone()
        } else {
            SessionDamage::None
        };
    }
}

fn can_attempt_dmabuf_submit(copy: &PendingCopy, pass: &RenderPass<'_>) -> bool {
    let Some(ref pin) = pass.source_pin else {
        return true;
    };
    if pin.output_id() != copy.geom.output_id {
        return true;
    }
    pass.pinned_slots
        .as_deref()
        .is_none_or(|registry| registry.can_pin_slot(pin.output_id(), pin.slot_key()))
}

fn prepare_dmabuf_planes<'a>(
    state: &KylverState,
    dmabuf: &'a Dmabuf,
    size: (u32, u32),
    allow_hdr: bool,
) -> Result<Vec<DmabufPlaneDesc<'a>>, FailureReason> {
    if validate_dmabuf_constraints(state, dmabuf, size, allow_hdr).is_err() {
        return Err(FailureReason::BufferConstraints);
    }
    let num_planes = dmabuf.num_planes();
    let mut planes = Vec::with_capacity(num_planes);
    for ((fd, offset), stride) in dmabuf.handles().zip(dmabuf.offsets()).zip(dmabuf.strides()) {
        planes.push(DmabufPlaneDesc { fd, offset, stride });
    }
    if planes.len() != num_planes {
        return Err(FailureReason::BufferConstraints);
    }
    Ok(planes)
}

fn duplicate_sync_fd_for_calloop(sync_fd: &OwnedFd) -> Option<OwnedFd> {
    match fcntl_dupfd_cloexec(sync_fd.as_fd(), 0) {
        Ok(dup) => Some(dup),
        Err(err) => {
            warn!(error = %err, "failed to duplicate capture release sync_file for calloop");
            None
        }
    }
}

fn clone_source_surface<'a>(src: &CaptureSourceSurface<'a>) -> CaptureSourceSurface<'a> {
    CaptureSourceSurface {
        wgpu_texture: src.wgpu_texture,
        external_dmabuf: src.external_dmabuf.as_ref().map(|dmabuf| {
            kylver_gpu::CaptureSourceDmabuf {
                desc: dmabuf.desc,
                cache_key: dmabuf.cache_key,
                ready_sync_fd: dmabuf
                    .ready_sync_fd
                    .as_ref()
                    .and_then(|fd| fcntl_dupfd_cloexec(fd.as_fd(), 0).ok()),
                source_transform: dmabuf.source_transform,
                transfer: dmabuf.transfer,
            }
        }),
        src_swap_rb: src.src_swap_rb,
    }
}

fn submit_async_dmabuf_blit(
    state: &mut KylverState,
    copy: &PendingCopy,
    pass: &mut RenderPass<'_>,
    dmabuf: &Dmabuf,
    paint_cursors: bool,
) -> Result<(AsyncCaptureSubmission, bool), Option<FailureReason>> {
    let geom = &copy.geom;
    let live_size = (geom.crop.width, geom.crop.height);
    let planes =
        prepare_dmabuf_planes(state, dmabuf, live_size, geom.output_is_hdr).map_err(Some)?;
    let fmt = dmabuf.format();
    let dst_desc = ScanoutDmabufDesc {
        width: live_size.0,
        height: live_size.1,
        fourcc: fmt.code as u32,
        modifier: u64::from(fmt.modifier),
        planes: &planes,
    };
    let dst_buffer_id = state.client_buffer_id(&copy.buffer);
    let (write_rects, target_contents) = union_session_and_client_damage(
        &copy.submitted_damage,
        &copy.client_damage_rects,
        live_size,
        copy.has_delivered_frame,
    );
    let opts = StageBRenderOptions {
        include_cursor: paint_cursors,
        exclude_capture_ui: true,
        only_window: geom.only_window,
        target_source_key: None,
    };
    let Some(explicit_sync) = pass.explicit_sync.as_deref_mut() else {
        return Err(None);
    };
    let source_surface = pass.source_surface.as_ref().map(clone_source_surface);
    let hdr_pin = pass
        .source_pin
        .as_ref()
        .filter(|pin| pin.output_id() == geom.output_id)
        .and_then(CaptureSourcePin::hdr_slot)
        .cloned();
    let request = CaptureRequest {
        state,
        panel_host: pass.panel_host,
        rendered_output: pass.rendered_output,
        rendered_output_id: pass.rendered_output_id,
        rendered_has_cursor: pass.include_software_cursor,
        target: SceneCaptureTarget {
            spec: geom.target_spec,
            crop: geom.crop,
            options: opts,
        },
    };
    pass.scene
        .capture_dmabuf_async_for_output_with_damage(
            request,
            source_surface,
            hdr_pin.as_deref(),
            &dst_desc,
            Some(dst_buffer_id),
            (target_contents, &write_rects),
            explicit_sync,
        )
        .map_err(|err| {
            warn!(error = %err, "async ext-image-copy-capture DMA-BUF blit failed");
            Some(FailureReason::Unknown)
        })
}

fn finish_or_track_async_dmabuf_submission(
    state: &mut KylverState,
    frame_id: ImageCopyFrameId,
    copy: &PendingCopy,
    pass: &mut RenderPass<'_>,
    dmabuf: &Dmabuf,
    (mut submission, used_rendered_source): (AsyncCaptureSubmission, bool),
) {
    let geom = &copy.geom;
    let live_size = (geom.crop.width, geom.crop.height);
    let transform = output_transform_to_wl(geom.target_spec.transform);
    let timestamp = presentation_timestamp_for_output(state, geom.output_id);
    let protocol_damage = copy
        .submitted_damage
        .to_protocol_rects(live_size, copy.has_delivered_frame);

    let (is_sync_fd_backed, calloop_fd) = if let Some(sync_fd) = submission.release_sync_fd() {
        attach_release_sync_fd_to_dst_dmabuf(dmabuf, sync_fd);
        if matches!(poll_fd_ready(sync_fd.as_fd(), Some(0)), Ok(true)) {
            emit_frame_ready(
                &copy.resource,
                transform,
                live_size,
                &protocol_damage,
                timestamp,
            );
            mark_session_delivered(&mut state.image_capture, copy.session_id);
            drop(submission);
            return;
        }
        let dup =
            duplicate_sync_fd_for_calloop(sync_fd).or_else(|| submission.take_release_sync_fd());
        (true, dup)
    } else {
        (false, None)
    };

    let source_pin = if used_rendered_source {
        pass.source_pin
            .as_ref()
            .filter(|pin| pin.output_id() == geom.output_id)
            .map(CaptureSourcePin::duplicate)
    } else {
        None
    };
    if let Some(ref pin) = source_pin
        && let Some(registry) = pass.pinned_slots.as_deref_mut()
    {
        let _ = registry.pin_slot(pin.output_id(), pin.slot_key());
    }

    let job_id = state.image_capture.allocate_dmabuf_job_id();
    state.image_capture.pending_async_dmabuf.insert(
        job_id,
        PendingAsyncDmabufFrame {
            job_id,
            frame_id,
            resource: copy.resource.clone(),
            session_id: copy.session_id,
            output_id: geom.output_id,
            size: live_size,
            transform,
            timestamp,
            is_sync_fd_backed,
            cancelled: false,
            source_pin,
            submitted_damage: copy.submitted_damage.clone(),
            damage_rects: protocol_damage,
            submission,
        },
    );
    if let Some(fd) = calloop_fd {
        state
            .image_capture
            .pending_dmabuf_sync_registrations
            .push((job_id, fd));
    }
}

impl KylverState {
    pub(super) fn enqueue_content_dmabuf_async(
        &mut self,
        frame_id: ImageCopyFrameId,
        copy: &PendingCopy,
        pass: &mut RenderPass<'_>,
        paint_cursors: bool,
    ) {
        let geom = &copy.geom;
        let live_size = (geom.crop.width, geom.crop.height);
        if !self.validate_copy(copy, live_size, true, geom.output_is_hdr) {
            return;
        }
        let Ok(dmabuf) = smithay::wayland::dmabuf::get_dmabuf(&copy.buffer).cloned() else {
            self.image_capture
                .restore_session_damage(copy.session_id, &copy.submitted_damage);
            copy.resource.failed(FailureReason::BufferConstraints);
            return;
        };
        if !can_attempt_dmabuf_submit(copy, pass) {
            restore_pending_frame(self, frame_id, copy, false);
            return;
        }
        match check_dst_dmabuf_write_fence(&dmabuf) {
            DstFenceCheck::Ready => {}
            DstFenceCheck::Waiting(fence_fd) => {
                restore_pending_frame(self, frame_id, copy, true);
                self.image_capture
                    .pending_dst_fence_waits
                    .push(PendingDstFenceWait {
                        frame_id,
                        output_id: geom.output_id,
                        fence_fd,
                    });
                return;
            }
            DstFenceCheck::Failed => {
                self.image_capture
                    .restore_session_damage(copy.session_id, &copy.submitted_damage);
                copy.resource.failed(FailureReason::Unknown);
                return;
            }
        }
        match submit_async_dmabuf_blit(self, copy, pass, &dmabuf, paint_cursors) {
            Ok(outcome) => finish_or_track_async_dmabuf_submission(
                self, frame_id, copy, pass, &dmabuf, outcome,
            ),
            Err(Some(reason)) => {
                self.image_capture
                    .restore_session_damage(copy.session_id, &copy.submitted_damage);
                copy.resource.failed(reason);
            }
            Err(None) => self.copy_content(copy, pass, paint_cursors),
        }
    }

    pub fn finish_async_dmabuf_job(
        &mut self,
        job_id: AsyncDmabufJobId,
    ) -> Option<CaptureSourcePin> {
        let pending = self.image_capture.pending_async_dmabuf.remove(&job_id)?;
        let should_deliver = !pending.cancelled
            && !self.capture_blocked()
            && pending.resource.is_alive()
            && self
                .image_capture
                .sessions
                .get(&pending.session_id)
                .is_some_and(|s| !s.stopped);
        if should_deliver {
            let ts = if pending.timestamp.is_zero() {
                presentation_timestamp_for_output(self, pending.output_id)
            } else {
                pending.timestamp
            };
            emit_frame_ready(
                &pending.resource,
                pending.transform,
                pending.size,
                &pending.damage_rects,
                ts,
            );
            mark_session_delivered(&mut self.image_capture, pending.session_id);
        } else {
            self.image_capture
                .restore_session_damage(pending.session_id, &pending.submitted_damage);
            if !pending.cancelled && pending.resource.is_alive() {
                let reason = if self.capture_blocked() {
                    FailureReason::Unknown
                } else {
                    FailureReason::Stopped
                };
                pending.resource.failed(reason);
            }
        }
        drop(pending.submission);
        pending.source_pin
    }

    pub fn poll_async_dmabuf_jobs(&mut self, device: &wgpu::Device) -> Vec<CaptureSourcePin> {
        let ready_ids: Vec<AsyncDmabufJobId> = self
            .image_capture
            .pending_async_dmabuf
            .values()
            .filter(|job| !job.is_sync_fd_backed)
            .filter(|job| match job.submission.wgpu_submission() {
                Some(idx) => poll_dmabuf_submission_nonblocking(device, idx),
                None => true,
            })
            .map(|job| job.job_id)
            .collect();
        let mut released_pins = Vec::new();
        for job_id in ready_ids {
            if let Some(pin) = self.finish_async_dmabuf_job(job_id) {
                released_pins.push(pin);
            }
        }
        released_pins
    }
}

fn poll_dmabuf_submission_nonblocking(
    device: &wgpu::Device,
    submission_idx: &wgpu::SubmissionIndex,
) -> bool {
    match device.poll(wgpu::PollType::Wait {
        submission_index: Some(submission_idx.clone()),
        timeout: Some(Duration::ZERO),
    }) {
        Ok(wgpu::PollStatus::WaitSucceeded | wgpu::PollStatus::QueueEmpty) => true,
        Ok(wgpu::PollStatus::Poll) | Err(wgpu::PollError::Timeout) => false,
        Err(err) => {
            debug!(
                error = %err,
                "non-blocking async DMA-BUF submission poll returned error"
            );
            false
        }
    }
}

impl ImageCopyCaptureManager {
    pub(super) fn allocate_dmabuf_job_id(&mut self) -> AsyncDmabufJobId {
        let id = AsyncDmabufJobId(self.next_dmabuf_job_id);
        self.next_dmabuf_job_id = self.next_dmabuf_job_id.saturating_add(1).max(1);
        id
    }

    #[must_use]
    pub fn has_async_dmabuf_in_flight(&self) -> bool {
        !self.pending_async_dmabuf.is_empty()
    }

    #[must_use]
    pub fn has_polling_async_dmabuf_in_flight(&self) -> bool {
        self.pending_async_dmabuf
            .values()
            .any(|job| !job.is_sync_fd_backed)
    }

    pub fn take_pending_dst_fence_waits(&mut self) -> Vec<PendingDstFenceWait> {
        std::mem::take(&mut self.pending_dst_fence_waits)
    }

    pub fn take_cancelled_dst_wait_frames(&mut self) -> Vec<ImageCopyFrameId> {
        std::mem::take(&mut self.cancelled_dst_wait_frames)
    }

    pub fn take_pending_dmabuf_sync_registrations(&mut self) -> Vec<(AsyncDmabufJobId, OwnedFd)> {
        std::mem::take(&mut self.pending_dmabuf_sync_registrations)
    }

    pub fn take_cancelled_async_dmabuf_jobs(&mut self) -> Vec<AsyncDmabufJobId> {
        std::mem::take(&mut self.cancelled_async_dmabuf_jobs)
    }

    pub fn take_async_dmabuf_job(
        &mut self,
        job_id: AsyncDmabufJobId,
    ) -> Option<PendingAsyncDmabufFrame> {
        self.pending_async_dmabuf.remove(&job_id)
    }

    pub fn restore_cancelled_dmabuf_job(&mut self, job: PendingAsyncDmabufFrame) {
        self.pending_async_dmabuf.insert(job.job_id, job);
    }

    pub fn mark_dmabuf_job_polling_fallback(&mut self, job_id: AsyncDmabufJobId) {
        if let Some(job) = self.pending_async_dmabuf.get_mut(&job_id) {
            job.is_sync_fd_backed = false;
        }
    }

    pub fn mark_dst_fence_ready(&mut self, frame_id: ImageCopyFrameId) -> bool {
        let Some(frame) = self.frames.get_mut(&frame_id) else {
            return false;
        };
        if frame.waiting_on_dst_fence && frame.pending_capture && !frame.completed {
            frame.waiting_on_dst_fence = false;
            true
        } else {
            false
        }
    }

    pub fn fail_dst_fence_wait(&mut self, frame_id: ImageCopyFrameId) {
        let mut restore = None;
        if let Some(frame) = self.frames.get_mut(&frame_id) {
            let was_active =
                frame.waiting_on_dst_fence && frame.pending_capture && !frame.completed;
            frame.waiting_on_dst_fence = false;
            frame.pending_capture = false;
            frame.completed = true;
            frame.attached_buffer = None;
            let prior = frame.submitted_damage.take();
            if !prior.is_empty() {
                restore = Some((frame.session_id, prior));
            }
            if was_active && frame.resource.is_alive() {
                frame.resource.failed(FailureReason::Unknown);
            }
        }
        if let Some((session_id, prior)) = restore {
            self.restore_session_damage(session_id, &prior);
        }
    }

    pub fn cancel_dmabuf_jobs_for_frame(&mut self, frame_id: ImageCopyFrameId) {
        let matching: Vec<(AsyncDmabufJobId, ImageCopySessionId)> = self
            .pending_async_dmabuf
            .values()
            .filter(|job| job.frame_id == frame_id && !job.cancelled)
            .map(|job| (job.job_id, job.session_id))
            .collect();
        for (job_id, session_id) in matching {
            self.mark_dmabuf_job_cancelled(job_id, session_id, None);
        }
    }

    pub(super) fn cancel_all_dmabuf_jobs_for_session_lock(&mut self) {
        let jobs: Vec<(AsyncDmabufJobId, ImageCopySessionId)> = self
            .pending_async_dmabuf
            .values()
            .filter(|job| !job.cancelled)
            .map(|job| (job.job_id, job.session_id))
            .collect();
        for (job_id, session_id) in jobs {
            self.mark_dmabuf_job_cancelled(job_id, session_id, Some(FailureReason::Unknown));
        }
    }

    fn mark_dmabuf_job_cancelled(
        &mut self,
        job_id: AsyncDmabufJobId,
        session_id: ImageCopySessionId,
        fail_reason: Option<FailureReason>,
    ) {
        let Some(job) = self.pending_async_dmabuf.get_mut(&job_id) else {
            return;
        };
        job.cancelled = true;
        let prior = job.submitted_damage.clone();
        if let Some(reason) = fail_reason
            && job.resource.is_alive()
        {
            job.resource.failed(reason);
        }
        if !prior.is_empty() {
            self.restore_session_damage(session_id, &prior);
        } else if let Some(session) = self.sessions.get_mut(&session_id)
            && !session.stopped
        {
            session.damage.mark_full();
        }
        self.cancelled_async_dmabuf_jobs.push(job_id);
    }

    pub fn fail_pending_async_dmabuf_for_gpu_lost(&mut self) {
        self.pending_dst_fence_waits.clear();
        self.cancelled_dst_wait_frames.clear();
        self.pending_dmabuf_sync_registrations.clear();
        self.cancelled_async_dmabuf_jobs.clear();
        let mut restored = Vec::new();
        for frame in self.frames.values_mut() {
            frame.waiting_on_dst_fence = false;
            let prior = frame.submitted_damage.take();
            if !prior.is_empty() {
                restored.push((frame.session_id, prior));
            }
        }
        for (_, job) in self.pending_async_dmabuf.drain() {
            restored.push((job.session_id, job.submitted_damage));
            if !job.cancelled && job.resource.is_alive() {
                job.resource.failed(FailureReason::Unknown);
            }
            drop(job.submission);
            drop(job.source_pin);
        }
        for (session_id, prior) in restored {
            self.restore_session_damage(session_id, &prior);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_capture::{
        CaptureSourceTarget, ImageCopyFrame, ImageCopyFrameData, ImageCopySession,
        ImageCopySessionData, SessionKind,
    };
    use smithay::reexports::{
        calloop::{EventLoop, Interest, Mode, PostAction, RegistrationToken, generic::Generic},
        wayland_protocols::ext::image_copy_capture::v1::server::ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
        wayland_server::{Display, backend::ClientData},
    };
    use std::{io::Write, os::unix::net::UnixStream};

    #[derive(Debug, Default)]
    struct TestClientData;
    impl ClientData for TestClientData {}

    fn test_session_and_frame(
        display: &mut Display<KylverState>,
        manager: &mut ImageCopyCaptureManager,
    ) -> (ImageCopySessionId, ImageCopyFrameId, ImageCopyFrameData) {
        let (server_sock, _client_sock) = UnixStream::pair().expect("UnixStream::pair");
        let mut dh = display.handle();
        let client = dh
            .insert_client(server_sock, Arc::new(TestClientData))
            .expect("insert_client");
        let session_id = manager.allocate_session_id();
        let session_data = ImageCopySessionData::new(session_id);
        let live_flag = Arc::clone(&session_data.live_frame);
        let session_res = client
            .create_resource::<ExtImageCopyCaptureSessionV1, _, KylverState>(&dh, 1, session_data)
            .expect("session resource");

        let frame_id = manager.allocate_frame_id();
        let frame_data = ImageCopyFrameData::active(frame_id, live_flag);
        let frame_res = client
            .create_resource::<ExtImageCopyCaptureFrameV1, _, KylverState>(
                &dh,
                1,
                ImageCopyFrameData::inert(),
            )
            .expect("frame resource");

        manager.sessions.insert(
            session_id,
            ImageCopySession {
                resource: session_res,
                target: CaptureSourceTarget::Output("HDMI-A-1".to_owned()),
                kind: SessionKind::Content {
                    paint_cursors: false,
                },
                current_size: (64, 64),
                current_is_hdr: false,
                damage: SessionDamage::Full,
                has_delivered_frame: true,
                last_cursor_inside: false,
                last_cursor_rect: None,
                live_frame: Some(frame_id),
                stopped: false,
                resource_destroyed: false,
            },
        );
        manager.frames.insert(
            frame_id,
            ImageCopyFrame {
                resource: frame_res,
                session_id,
                session_stopped: false,
                attached_buffer: None,
                damage_rects: Vec::new(),
                submitted_damage: SessionDamage::None,
                captured: true,
                completed: false,
                pending_capture: true,
                waiting_on_dst_fence: true,
            },
        );
        (session_id, frame_id, frame_data)
    }

    #[test]
    fn output_slot_pin_registry_enforces_single_distinct_slot_per_output() {
        let mut reg = OutputSlotPinRegistry::new();
        let out_a = OutputId(1);
        let out_b = OutputId(2);

        assert!(reg.can_accept_new_pin(out_a));
        assert!(reg.pin_slot(out_a, 10));
        assert_eq!(reg.pinned_distinct_slots_for_output(out_a), 1);
        assert!(!reg.can_accept_new_pin(out_a));

        // Concurrent capture reading the same slot shares the single pin.
        assert!(reg.can_pin_slot(out_a, 10));
        assert!(reg.pin_slot(out_a, 10));
        assert_eq!(reg.pinned_distinct_slots_for_output(out_a), 1);

        // Second distinct slot on the same output is blocked; other output is unaffected.
        assert!(!reg.can_pin_slot(out_a, 20));
        assert!(!reg.pin_slot(out_a, 20));
        assert!(reg.pin_slot(out_b, 30));

        // One release still keeps slot 10 pinned until refcount reaches 0.
        reg.release_slot(out_a, 10);
        assert!(reg.is_slot_pinned(out_a, 10));
        assert!(!reg.can_pin_slot(out_a, 20));

        reg.release_slot(out_a, 10);
        assert!(!reg.is_slot_pinned(out_a, 10));
        assert!(reg.can_accept_new_pin(out_a));
        assert!(reg.pin_slot(out_a, 20));
    }

    #[test]
    fn waiting_on_dst_fence_calloop_wakeup_makes_frame_due() {
        struct WaitLoopState {
            manager: ImageCopyCaptureManager,
            tokens: HashMap<ImageCopyFrameId, RegistrationToken>,
            wakeups: usize,
        }

        let mut display = Display::<KylverState>::new().expect("display");
        let mut state = WaitLoopState {
            manager: ImageCopyCaptureManager::new(),
            tokens: HashMap::new(),
            wakeups: 0,
        };
        let (_session_id, frame_id, _frame_data) =
            test_session_and_frame(&mut display, &mut state.manager);
        assert!(!state.manager.has_due_frames());

        let (read_sock, mut write_sock) = UnixStream::pair().expect("UnixStream::pair");
        let mut event_loop = EventLoop::<WaitLoopState>::try_new().expect("EventLoop");
        let source = Generic::new(OwnedFd::from(read_sock), Interest::READ, Mode::Level);
        let token = event_loop
            .handle()
            .insert_source(source, move |_, _, st: &mut WaitLoopState| {
                st.tokens.remove(&frame_id);
                if st.manager.mark_dst_fence_ready(frame_id) {
                    st.wakeups += 1;
                }
                Ok(PostAction::Remove)
            })
            .expect("insert dst wait");
        state.tokens.insert(frame_id, token);

        event_loop
            .dispatch(Some(Duration::ZERO), &mut state)
            .expect("dispatch unsignaled");
        assert!(!state.manager.has_due_frames());
        assert_eq!(state.wakeups, 0);

        write_sock.write_all(&[1]).expect("signal dst write fence");
        event_loop
            .dispatch(Some(Duration::from_millis(50)), &mut state)
            .expect("dispatch signaled");
        assert!(state.manager.has_due_frames());
        assert_eq!(state.wakeups, 1);
        assert!(state.tokens.is_empty());
    }

    #[test]
    fn waiting_on_dst_fence_mid_wait_cancel_disarms_calloop_and_restores_dirty() {
        struct WaitLoopState {
            manager: ImageCopyCaptureManager,
            tokens: HashMap<ImageCopyFrameId, RegistrationToken>,
            wakeups: usize,
        }

        let mut display = Display::<KylverState>::new().expect("display");
        let mut state = WaitLoopState {
            manager: ImageCopyCaptureManager::new(),
            tokens: HashMap::new(),
            wakeups: 0,
        };
        let (session_id, frame_id, frame_data) =
            test_session_and_frame(&mut display, &mut state.manager);
        if let Some(session) = state.manager.sessions.get_mut(&session_id) {
            session.damage = SessionDamage::None;
        }

        let (read_sock, mut write_sock) = UnixStream::pair().expect("UnixStream::pair");
        let mut event_loop = EventLoop::<WaitLoopState>::try_new().expect("EventLoop");
        let source = Generic::new(OwnedFd::from(read_sock), Interest::READ, Mode::Level);
        let token = event_loop
            .handle()
            .insert_source(source, move |_, _, st: &mut WaitLoopState| {
                st.tokens.remove(&frame_id);
                st.wakeups += 1;
                Ok(PostAction::Remove)
            })
            .expect("insert dst wait");
        state.tokens.insert(frame_id, token);

        state.manager.handle_frame_destroyed(&frame_data);
        let cancelled = state.manager.take_cancelled_dst_wait_frames();
        assert_eq!(cancelled, vec![frame_id]);
        assert!(
            state
                .manager
                .sessions
                .get(&session_id)
                .is_some_and(|s| !s.damage.is_empty())
        );
        for id in cancelled {
            if let Some(tok) = state.tokens.remove(&id) {
                event_loop.handle().remove(tok);
            }
        }

        assert_eq!(
            write_sock.write(&[1]).err().map(|err| err.kind()),
            Some(std::io::ErrorKind::BrokenPipe)
        );
        event_loop
            .dispatch(Some(Duration::ZERO), &mut state)
            .expect("dispatch after cancel");
        assert_eq!(state.wakeups, 0);
        assert!(state.tokens.is_empty());
    }

    #[test]
    fn fail_pending_async_dmabuf_for_gpu_lost_clears_all_queues_and_wait_flags() {
        let mut display = Display::<KylverState>::new().expect("display");
        let mut manager = ImageCopyCaptureManager::new();
        let (_session_id, frame_id, _frame_data) =
            test_session_and_frame(&mut display, &mut manager);
        let (wait_fd, _) = UnixStream::pair().expect("UnixStream::pair");
        let (sync_fd, _) = UnixStream::pair().expect("UnixStream::pair");

        manager.pending_dst_fence_waits.push(PendingDstFenceWait {
            frame_id,
            output_id: OutputId(1),
            fence_fd: wait_fd.into(),
        });
        manager.cancelled_dst_wait_frames.push(frame_id);
        manager
            .pending_dmabuf_sync_registrations
            .push((AsyncDmabufJobId(1), sync_fd.into()));
        manager
            .cancelled_async_dmabuf_jobs
            .push(AsyncDmabufJobId(2));

        manager.fail_pending_async_dmabuf_for_gpu_lost();

        assert!(!manager.has_async_dmabuf_in_flight());
        assert!(!manager.has_polling_async_dmabuf_in_flight());
        assert!(manager.take_pending_dst_fence_waits().is_empty());
        assert!(manager.take_cancelled_dst_wait_frames().is_empty());
        assert!(manager.take_pending_dmabuf_sync_registrations().is_empty());
        assert!(manager.take_cancelled_async_dmabuf_jobs().is_empty());
        assert!(
            manager
                .frames
                .get(&frame_id)
                .is_some_and(|f| !f.waiting_on_dst_fence)
        );
    }
}
