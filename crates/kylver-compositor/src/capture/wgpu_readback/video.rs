// SPDX-License-Identifier: MIT

use std::{
    os::fd::{AsFd, OwnedFd},
    sync::Arc,
    time::Instant,
};

use kylver_core::OutputId;
use kylver_gpu::{
    CaptureCropRect, CaptureTargetContents, ClientBufferId, DmabufPlaneDesc, ExplicitSyncPool,
    MappedCaptureFrame, PhysicalRect, ScanoutDmabufDesc,
};
use kylver_protocol::ipc::CaptureEventPayload;
use smithay::reexports::rustix::io::fcntl_dupfd_cloexec;
use tracing::{debug, info, warn};

use super::super::{
    ActiveRecording, AsyncCaptureCompletion, CaptureActionOutcome, fit_fixed_size_crop,
    logical_rect_to_region,
    recording::client::{PendingRingSubmit, RecordingRingBackend, SlotDamage},
};
use super::{CaptureManager, WgpuCaptureCtx, clamp_region_to_crop};
use crate::backend::scene::{
    CaptureRequest, OutputRenderTargetSpec, SceneCaptureTarget, StageBRenderOptions,
    output_id_is_hdr,
};

const HDR10_OUTPUT_TURNED_SDR_MSG: &str =
    "HDR was turned off on the recorded output; HDR10 recording was finalized cleanly";
const HDR10_WINDOW_MOVED_TO_SDR_MSG: &str =
    "Recorded window moved to an SDR output; HDR10 recording was finalized cleanly";

enum RecordingFrameTarget {
    Ready {
        spec: OutputRenderTargetSpec,
        crop: CaptureCropRect,
        updated_window_target: Option<(OutputId, [i32; 4])>,
    },
    SkipFrame,
    FinalizeHdr10 {
        output_id: OutputId,
        message: &'static str,
    },
    FinalizeWindowRemoved(kylver_core::WindowId),
}

enum PreparedRecordingFrame {
    Ready {
        spec: OutputRenderTargetSpec,
        crop: CaptureCropRect,
        needs_snapshot: bool,
    },
    Skip,
    StoppedNeedsSnapshot,
}

fn finalize_hdr10_recording(
    manager: &mut CaptureManager,
    shell: &mut crate::shell_protocol::ShellProtocolState,
    target_oid: OutputId,
    message: &str,
) {
    info!(output_id = target_oid.0, "{message}");
    if let Ok(CaptureActionOutcome::Ok {
        event: Some(ev), ..
    }) = manager.stop_recording()
    {
        shell.send_capture_event(&ev);
    }
    let _ = manager.async_tx.send(AsyncCaptureCompletion::Error {
        message: message.to_owned(),
    });
}

fn finalize_hdr10_if_output_turned_sdr(
    state: &mut crate::state::KylverState,
    manager: &mut CaptureManager,
) -> bool {
    let Some((is_hdr10, target_oid)) = manager
        .active_recording
        .as_ref()
        .map(|r| (r.is_hdr10, r.target_output_id))
    else {
        return false;
    };
    if !is_hdr10 || output_id_is_hdr(state, target_oid) {
        return false;
    }
    finalize_hdr10_recording(
        manager,
        &mut state.shell,
        target_oid,
        HDR10_OUTPUT_TURNED_SDR_MSG,
    );
    true
}

fn resolve_window_frame_target(
    state: &crate::state::KylverState,
    rec: &ActiveRecording,
    win_id: kylver_core::WindowId,
) -> RecordingFrameTarget {
    let Some(win) = state.core.window(win_id) else {
        return RecordingFrameTarget::FinalizeWindowRemoved(win_id);
    };
    if win.is_hidden() {
        return RecordingFrameTarget::SkipFrame;
    }
    let Some(geom) = crate::image_capture::resolve_window_geometry(state, win_id) else {
        return RecordingFrameTarget::SkipFrame;
    };
    if rec.is_hdr10 && !geom.output_is_hdr {
        return RecordingFrameTarget::FinalizeHdr10 {
            output_id: geom.output_id,
            message: HDR10_WINDOW_MOVED_TO_SDR_MSG,
        };
    }
    let (target_spec, unrotated_crop) = crate::image_capture::unrotated_window_render_target(&geom);
    let output_dims = target_spec.physical_size;
    let Some(crop) = fit_fixed_size_crop(unrotated_crop, rec.width, rec.height, output_dims) else {
        debug!(
            expected_w = rec.width,
            expected_h = rec.height,
            out_w = output_dims.0,
            out_h = output_dims.1,
            "skipping recording frame: output smaller than recording dimensions"
        );
        return RecordingFrameTarget::SkipFrame;
    };
    RecordingFrameTarget::Ready {
        spec: target_spec,
        crop,
        updated_window_target: Some((
            geom.output_id,
            logical_rect_to_region(geom.local_logical_rect),
        )),
    }
}

fn resolve_recording_frame_target(
    state: &crate::state::KylverState,
    rec: &ActiveRecording,
    fallback_dims: (u32, u32),
) -> RecordingFrameTarget {
    if let Some(win_id) = rec.only_window {
        return resolve_window_frame_target(state, rec, win_id);
    }
    let target_oid = rec.target_output_id;
    let target_spec = state
        .outputs
        .get(target_oid)
        .map(super::super::output_render_target_spec)
        .unwrap_or_else(|| OutputRenderTargetSpec::unscaled(target_oid, fallback_dims));
    let output_dims = target_spec.physical_size;
    let crop = clamp_region_to_crop(rec.region, output_dims.0, output_dims.1);
    if crop.width != rec.width || crop.height != rec.height {
        debug!(
            expected_w = rec.width,
            expected_h = rec.height,
            crop_w = crop.width,
            crop_h = crop.height,
            "skipping recording frame due to output/recording dimension mismatch"
        );
        return RecordingFrameTarget::SkipFrame;
    }
    RecordingFrameTarget::Ready {
        spec: target_spec,
        crop,
        updated_window_target: None,
    }
}

fn apply_recording_frame_target(
    state: &mut crate::state::KylverState,
    manager: &mut CaptureManager,
    fallback_dims: (u32, u32),
) -> PreparedRecordingFrame {
    let target = {
        let Some(rec) = manager.active_recording.as_ref() else {
            return PreparedRecordingFrame::Skip;
        };
        resolve_recording_frame_target(state, rec, fallback_dims)
    };
    match target {
        RecordingFrameTarget::Ready {
            spec,
            crop,
            updated_window_target,
        } => {
            let mut needs_snapshot = false;
            if let Some((output_id, region)) = updated_window_target
                && let Some(rec) = manager.active_recording.as_mut()
                && (rec.target_output_id != output_id || rec.region != region)
            {
                rec.target_output_id = output_id;
                rec.region = region;
                rec.ring.mark_full_damage();
                needs_snapshot = true;
            }
            PreparedRecordingFrame::Ready {
                spec,
                crop,
                needs_snapshot,
            }
        }
        RecordingFrameTarget::SkipFrame => {
            if let Some(rec) = manager.active_recording.as_mut() {
                rec.next_frame_at = Instant::now() + rec.frame_interval;
            }
            PreparedRecordingFrame::Skip
        }
        RecordingFrameTarget::FinalizeHdr10 { output_id, message } => {
            finalize_hdr10_recording(manager, &mut state.shell, output_id, message);
            PreparedRecordingFrame::StoppedNeedsSnapshot
        }
        RecordingFrameTarget::FinalizeWindowRemoved(win_id) => {
            info!(
                window_id = win_id.0,
                "recorded window disappeared; stopping recording cleanly"
            );
            if let Some(ev) = manager.stop_recording_for_removed_window(win_id) {
                state.shell.send_capture_event(&ev);
            }
            PreparedRecordingFrame::StoppedNeedsSnapshot
        }
    }
}

struct PreparedDmabufSlot {
    slot_idx: usize,
    buffer_id: ClientBufferId,
    width: u32,
    height: u32,
    fourcc: u32,
    modifier: u64,
    fd: OwnedFd,
    plane_meta: Vec<(u32, u32)>,
    was_defined: bool,
    contents: CaptureTargetContents,
    write_rects: Vec<PhysicalRect>,
    planar_pin: Option<Arc<kylver_gpu::RecordingRingSlot>>,
    packed_pin: Option<Arc<kylver_gpu::PackedRecordingRingSlot>>,
}

fn prepare_dmabuf_slot(rec: &mut ActiveRecording) -> Option<PreparedDmabufSlot> {
    let slot_idx = rec.ring.acquire_idle_slot()?;
    let damage = rec.ring.slot_damage(slot_idx).clone();
    match &rec.ring.backend {
        RecordingRingBackend::PlanarDmabuf {
            pool,
            slot_buffer_ids,
        } => {
            let slot = pool.slot_arc(slot_idx)?;
            let exported = slot.export_dmabuf().ok()?;
            let was_defined = slot.has_defined_contents();
            let (contents, write_rects) = resolve_slot_contents(was_defined, damage);
            let plane_meta = exported
                .planes
                .iter()
                .map(|p| (u32::try_from(p.offset).unwrap_or(0), p.stride))
                .collect();
            Some(PreparedDmabufSlot {
                slot_idx,
                buffer_id: slot_buffer_ids[slot_idx],
                width: exported.width,
                height: exported.height,
                fourcc: exported.fourcc,
                modifier: exported.modifier,
                fd: exported.fd,
                plane_meta,
                was_defined,
                contents,
                write_rects,
                planar_pin: Some(slot),
                packed_pin: None,
            })
        }
        RecordingRingBackend::PackedDmabuf {
            pool,
            slot_buffer_ids,
        } => {
            let slot = pool.slot_arc(slot_idx)?;
            let exported = slot.export_dmabuf().ok()?;
            let was_defined = slot.has_defined_contents();
            let (contents, write_rects) = resolve_slot_contents(was_defined, damage);
            Some(PreparedDmabufSlot {
                slot_idx,
                buffer_id: slot_buffer_ids[slot_idx],
                width: exported.width,
                height: exported.height,
                fourcc: exported.fourcc,
                modifier: exported.modifier,
                fd: exported.fd,
                plane_meta: vec![(exported.offset, exported.stride)],
                was_defined,
                contents,
                write_rects,
                planar_pin: None,
                packed_pin: Some(slot),
            })
        }
        _ => None,
    }
}

fn resolve_slot_contents(
    was_defined: bool,
    damage: SlotDamage,
) -> (CaptureTargetContents, Vec<PhysicalRect>) {
    if !was_defined {
        return (CaptureTargetContents::Discard, Vec::new());
    }
    match damage {
        SlotDamage::UnknownFull => (CaptureTargetContents::Discard, Vec::new()),
        SlotDamage::Rects(rects) if rects.is_empty() => {
            (CaptureTargetContents::Discard, Vec::new())
        }
        SlotDamage::Rects(rects) => (CaptureTargetContents::Preserve, rects),
    }
}

impl PreparedDmabufSlot {
    fn mark_defined(&self) {
        if let Some(ref s) = self.planar_pin {
            s.mark_contents_defined();
        }
        if let Some(ref s) = self.packed_pin {
            s.mark_contents_defined();
        }
    }

    fn rollback_defined(&self) {
        if let Some(ref s) = self.planar_pin {
            s.rollback_contents_defined(self.was_defined);
        }
        if let Some(ref s) = self.packed_pin {
            s.rollback_contents_defined(self.was_defined);
        }
    }
}

fn fail_recording_send(
    manager: &mut CaptureManager,
    shell: &mut crate::shell_protocol::ShellProtocolState,
    err: String,
) {
    warn!(error = %err, "failed to send frame to kylver-recorder; stopping recording");
    if let Ok(CaptureActionOutcome::Ok {
        event: Some(ev), ..
    }) = manager.stop_recording()
    {
        shell.send_capture_event(&ev);
    }
    shell.send_capture_event(&CaptureEventPayload::Error { message: err });
}

fn finish_dmabuf_submit(
    manager: &mut CaptureManager,
    shell: &mut crate::shell_protocol::ShellProtocolState,
    prepared: PreparedDmabufSlot,
    mut submission: crate::image_capture::AsyncCaptureSubmission,
) -> Option<OwnedFd> {
    prepared.mark_defined();
    let release_fd_for_tap = submission
        .release_sync_fd()
        .and_then(|fd| fcntl_dupfd_cloexec(fd.as_fd(), 0).ok());
    let acquire_fd_for_recorder = submission
        .release_sync_fd()
        .and_then(|fd| fcntl_dupfd_cloexec(fd.as_fd(), 0).ok());
    let release_sync_fd = submission.take_release_sync_fd();

    let send_res = {
        let Some(rec) = manager.active_recording.as_mut() else {
            return release_fd_for_tap;
        };
        let pts_ns = u64::try_from(rec.started_at.elapsed().as_nanos()).unwrap_or(u64::MAX);
        let seq = rec.ring.next_seq;
        let res = rec.client.as_ref().map_or_else(
            || Err("recorder client missing".to_owned()),
            |client| {
                client.send_frame(
                    u32::try_from(prepared.slot_idx).unwrap_or(0),
                    pts_ns,
                    seq,
                    acquire_fd_for_recorder.as_ref().map(AsFd::as_fd),
                )
            },
        );
        if res.is_ok() {
            rec.ring.mark_slot_submitted(prepared.slot_idx);
            rec.next_frame_at = (rec.next_frame_at + rec.frame_interval).max(Instant::now());
        }
        rec.ring.in_flight_submits.push(PendingRingSubmit {
            slot_idx: u32::try_from(prepared.slot_idx).unwrap_or(0),
            release_sync_fd,
            submission: Some(submission),
            planar_pin: prepared.planar_pin,
            packed_pin: prepared.packed_pin,
            source_pin: None,
        });
        res
    };
    if let Err(err) = send_res {
        fail_recording_send(manager, shell, err);
    }
    release_fd_for_tap
}

impl WgpuCaptureCtx<'_> {
    pub(super) fn attach_pending_recording_ring(&mut self, manager: &mut CaptureManager) -> bool {
        if !manager.has_pending_recording_attach() {
            return false;
        }
        let host = self.panel_host.context();
        let wants_planar = manager
            .active_recording
            .as_ref()
            .and_then(|r| r.pending_attach_format)
            .is_some_and(|fmt| {
                fmt.is_planar() || fmt == kylver_protocol::recorder::RecordingRingFormat::Auto
            });
        if wants_planar {
            let _ = self.scene.ensure_capture_context(host);
        }
        let capture_ctx = self.scene.capture_context_ref();
        match manager.try_attach_pending_gpu_ring(capture_ctx, Some(host)) {
            Ok(attached) => attached,
            Err(err) => {
                fail_recording_send(manager, &mut self.state.shell, err);
                true
            }
        }
    }

    pub(super) fn finalize_hdr10_if_output_turned_sdr(
        &mut self,
        manager: &mut CaptureManager,
    ) -> bool {
        finalize_hdr10_if_output_turned_sdr(self.state, manager)
    }

    pub(in crate::capture) fn record_tap_for_output(
        &mut self,
        manager: &mut CaptureManager,
        output_id: OutputId,
    ) -> (Option<OwnedFd>, bool) {
        let needs_attach = self.attach_pending_recording_ring(manager);
        let Some(rec) = manager.active_recording.as_ref() else {
            return (None, needs_attach);
        };
        if rec.target_output_id != output_id
            || !rec.is_ready_to_submit()
            || Instant::now() < rec.next_frame_at
        {
            return (None, needs_attach);
        }
        let out_size = self.state.core.output_size();
        let fallback_dims = (
            u32::try_from(out_size.width.max(1)).unwrap_or(1),
            u32::try_from(out_size.height.max(1)).unwrap_or(1),
        );
        let (rec_snapshot, release_fd) = self.record_if_due(manager, fallback_dims);
        (release_fd, needs_attach || rec_snapshot)
    }

    pub(super) fn record_if_due(
        &mut self,
        manager: &mut CaptureManager,
        fallback_dims: (u32, u32),
    ) -> (bool, Option<OwnedFd>) {
        let Some(rec) = manager.active_recording.as_ref() else {
            return (false, None);
        };
        if !rec.is_ready_to_submit() || Instant::now() < rec.next_frame_at {
            return (false, None);
        }
        let (target_spec, crop, needs_snapshot) =
            match apply_recording_frame_target(self.state, manager, fallback_dims) {
                PreparedRecordingFrame::Ready {
                    spec,
                    crop,
                    needs_snapshot,
                } => (spec, crop, needs_snapshot),
                PreparedRecordingFrame::Skip => return (false, None),
                PreparedRecordingFrame::StoppedNeedsSnapshot => return (true, None),
            };
        let Some(rec) = manager.active_recording.as_ref() else {
            return (needs_snapshot, None);
        };
        match rec.ring.backend {
            RecordingRingBackend::PendingAuto => (needs_snapshot, None),
            RecordingRingBackend::Headless => {
                if let Some(rec) = manager.active_recording.as_mut() {
                    rec.frames_written = rec.frames_written.saturating_add(1);
                    rec.ring.pending_damage = false;
                    rec.next_frame_at =
                        (rec.next_frame_at + rec.frame_interval).max(Instant::now());
                }
                (needs_snapshot, None)
            }
            RecordingRingBackend::PlanarDmabuf { .. }
            | RecordingRingBackend::PackedDmabuf { .. } => {
                let release_fd = self.submit_dmabuf_recording_frame(manager, target_spec, crop);
                (needs_snapshot, release_fd)
            }
            RecordingRingBackend::MemFd { .. } => {
                self.submit_memfd_recording_frame(manager, target_spec, crop);
                (needs_snapshot, None)
            }
        }
    }

    fn submit_dmabuf_recording_frame(
        &mut self,
        manager: &mut CaptureManager,
        target_spec: OutputRenderTargetSpec,
        crop: CaptureCropRect,
    ) -> Option<OwnedFd> {
        let prepared = {
            let rec = manager.active_recording.as_mut()?;
            prepare_dmabuf_slot(rec)?
        };
        let (target_oid, opts) = {
            let rec = manager.active_recording.as_ref()?;
            (
                rec.target_output_id,
                StageBRenderOptions {
                    include_cursor: rec.include_cursor,
                    exclude_capture_ui: true,
                    only_window: rec.only_window,
                    target_source_key: None,
                },
            )
        };
        let planes: Vec<DmabufPlaneDesc<'_>> = prepared
            .plane_meta
            .iter()
            .map(|&(offset, stride)| DmabufPlaneDesc {
                fd: prepared.fd.as_fd(),
                offset,
                stride,
            })
            .collect();
        let dst_desc = ScanoutDmabufDesc {
            width: prepared.width,
            height: prepared.height,
            fourcc: prepared.fourcc,
            modifier: prepared.modifier,
            planes: &planes,
        };
        let source_surface = self.source_surface.take();
        let hdr_pin_arc = self.hdr_pin.clone();
        let mut temp_sync = self
            .explicit_sync
            .is_none()
            .then(|| ExplicitSyncPool::new(self.panel_host.context()));
        let sync_pool = match self.explicit_sync.as_deref_mut() {
            Some(pool) => pool,
            None => temp_sync.as_mut().expect("temp ExplicitSyncPool"),
        };
        let mut request = CaptureRequest {
            state: self.state,
            panel_host: self.panel_host,
            rendered_output: self.rendered_output,
            rendered_output_id: self.rendered_output_id.or(Some(target_oid)),
            rendered_has_cursor: self.include_software_cursor,
            target: SceneCaptureTarget {
                spec: target_spec,
                crop,
                options: opts,
            },
        };
        if request.rendered_output_id.is_none() {
            request.rendered_output_id = Some(target_oid);
        }
        let res = self.scene.capture_dmabuf_async_for_output_with_damage(
            request,
            source_surface,
            hdr_pin_arc.as_deref(),
            &dst_desc,
            Some(prepared.buffer_id),
            (prepared.contents, &prepared.write_rects),
            sync_pool,
        );
        match res {
            Ok((submission, _used_rendered)) => {
                finish_dmabuf_submit(manager, &mut self.state.shell, prepared, submission)
            }
            Err(err) => {
                prepared.rollback_defined();
                warn!(error = %err, "GPU DMA-BUF recording blit failed");
                if let Some(rec) = manager.active_recording.as_mut() {
                    rec.next_frame_at = Instant::now() + rec.frame_interval;
                }
                None
            }
        }
    }

    fn submit_memfd_recording_frame(
        &mut self,
        manager: &mut CaptureManager,
        target_spec: OutputRenderTargetSpec,
        crop: CaptureCropRect,
    ) {
        let Some((session_id, slot_idx, is_hdr10, target_oid, frame_interval, opts)) =
            manager.active_recording.as_mut().and_then(|rec| {
                let slot_idx = rec.ring.acquire_idle_slot()?;
                Some((
                    rec.session_id,
                    slot_idx,
                    rec.is_hdr10,
                    rec.target_output_id,
                    rec.frame_interval,
                    StageBRenderOptions {
                        include_cursor: rec.include_cursor,
                        exclude_capture_ui: true,
                        only_window: rec.only_window,
                        target_source_key: None,
                    },
                ))
            })
        else {
            return;
        };
        let rendered_output_id = self.rendered_output_id;
        let (scene, mut request) = self.capture_request(SceneCaptureTarget {
            spec: target_spec,
            crop,
            options: opts,
        });
        request.rendered_output_id = rendered_output_id.or(Some(target_oid));
        let start_res = if is_hdr10 {
            scene.start_capture_region_hdr10_async_for_state(request)
        } else {
            scene.start_capture_region_async_for_state(request)
        };
        match start_res {
            Ok(Some(_ticket)) => {
                let slot_u32 = u32::try_from(slot_idx).unwrap_or(0);
                manager
                    .pending_async_recording_sessions
                    .push_back((session_id, slot_u32));
                if let Some(rec) = manager.active_recording.as_mut() {
                    rec.ring.mark_slot_submitted(slot_idx);
                    rec.next_frame_at = (rec.next_frame_at + frame_interval).max(Instant::now());
                }
                self.drain_async_wgpu_recording_frames(manager);
            }
            Ok(None) => {
                // Staging slots busy: apply backpressure without stalling VSync.
            }
            Err(err) => {
                warn!(error = %err, "video recording async capture frame failed");
                if let Some(rec) = manager.active_recording.as_mut() {
                    rec.next_frame_at = Instant::now() + frame_interval;
                }
            }
        }
    }

    pub(super) fn drain_async_wgpu_recording_frames(&mut self, manager: &mut CaptureManager) {
        if self.scene.capture_readback.in_flight_count() == 0 {
            manager.pending_async_recording_sessions.clear();
            return;
        }
        let ctx = self.panel_host.context();
        loop {
            let pending_meta = manager.pending_async_recording_sessions.front().copied();
            let mut copy_outcome: Option<Result<(), String>> = None;
            let poll_res = self.scene.capture_readback.try_poll_ready_with(
                ctx,
                |frame: MappedCaptureFrame<'_>| {
                    if let Some((session_id, slot_idx)) = pending_meta
                        && let Some(rec) = manager.active_recording.as_mut()
                        && rec.session_id == session_id
                    {
                        copy_outcome =
                            Some(write_mapped_frame_to_memfd_and_send(rec, slot_idx, &frame));
                    }
                },
            );
            match poll_res {
                Ok(Some(())) => {
                    let popped = manager.pending_async_recording_sessions.pop_front();
                    if let Some(Err(err)) = copy_outcome {
                        if let Some((sid, slot_idx)) = popped
                            && let Some(rec) = manager.active_recording.as_mut()
                            && rec.session_id == sid
                        {
                            let _ = rec.ring.release_slot(slot_idx as usize);
                        }
                        fail_recording_send(manager, &mut self.state.shell, err);
                    }
                }
                Ok(None) => break,
                Err(err) => {
                    if let Some((sid, slot_idx)) =
                        manager.pending_async_recording_sessions.pop_front()
                        && let Some(rec) = manager.active_recording.as_mut()
                        && rec.session_id == sid
                    {
                        let _ = rec.ring.release_slot(slot_idx as usize);
                    }
                    warn!(error = %err, "non-blocking recording capture poll failed");
                    break;
                }
            }
        }

        if self.scene.capture_readback.in_flight_count() == 0 {
            manager.pending_async_recording_sessions.clear();
        }
    }
}

fn write_mapped_frame_to_memfd_and_send(
    rec: &mut ActiveRecording,
    slot_idx: u32,
    frame: &MappedCaptureFrame<'_>,
) -> Result<(), String> {
    let RecordingRingBackend::MemFd { slots } = &mut rec.ring.backend else {
        return Err("recording ring is not in MemFd mode".to_owned());
    };
    let slot = slots
        .get_mut(slot_idx as usize)
        .ok_or_else(|| format!("memfd recording slot index {slot_idx} out of range"))?;
    slot.copy_from_mapped_frame(frame, rec.is_hdr10)?;
    let pts_ns = u64::try_from(rec.started_at.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let seq = rec.ring.next_seq;
    let client = rec
        .client
        .as_ref()
        .ok_or_else(|| "kylver-recorder client missing".to_owned())?;
    client.send_frame(slot_idx, pts_ns, seq, None)
}

#[cfg(test)]
impl CaptureManager {
    pub(in crate::capture) fn finalize_hdr10_if_output_turned_sdr_for_test(
        &mut self,
        state: &mut crate::state::KylverState,
    ) -> bool {
        finalize_hdr10_if_output_turned_sdr(state, self)
    }
}

#[cfg(test)]
impl crate::state::KylverState {
    pub(in crate::capture) fn process_recording_step_for_test(&mut self) -> bool {
        let out_size = self.core.output_size();
        let fallback_dims = (
            u32::try_from(out_size.width.max(1)).unwrap_or(1),
            u32::try_from(out_size.height.max(1)).unwrap_or(1),
        );
        let mut capture = std::mem::take(&mut self.capture);
        let (ready, needs_snapshot) = if finalize_hdr10_if_output_turned_sdr(self, &mut capture) {
            (false, true)
        } else {
            match apply_recording_frame_target(self, &mut capture, fallback_dims) {
                PreparedRecordingFrame::Ready { needs_snapshot, .. } => (true, needs_snapshot),
                PreparedRecordingFrame::Skip => (false, false),
                PreparedRecordingFrame::StoppedNeedsSnapshot => (false, true),
            }
        };
        self.capture = capture;
        if needs_snapshot {
            self.push_shell_state_snapshot();
        }
        ready
    }
}
