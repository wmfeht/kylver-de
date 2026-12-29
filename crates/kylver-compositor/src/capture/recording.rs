// SPDX-License-Identifier: MIT

use std::{
    fs,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use kylver_core::{
    OutputId, Size as CoreSize, WindowId,
    hdr::{BT2020_PRIMARIES, D65_WHITE},
};
use kylver_gpu::{ClientBufferId, PhysicalRect, VulkanCaptureContext, VulkanHostContext};
use kylver_protocol::{
    ipc::{CaptureAudioMode, CaptureEventPayload, CaptureTarget, WindowSummary},
    recorder::{Hdr10Metadata, RecorderEvent, RecorderStartConfig, RecordingRingFormat},
};
use tracing::{info, warn};

use super::{
    ActiveRecording, AsyncCaptureCompletion, CaptureActionOutcome, CaptureManager,
    ResolvedWindowRecording, paths::recording_path, resolve_target_region,
};

pub(super) mod client;

use client::{
    ProbeState, RecorderClient, RecorderHandshake, RecordingGpuContext, RecordingRingState,
    RetiredRecordingPin, is_hardware_encoder, select_encoder_plan, software_fallback_for_encoder,
    spawn_recorder_probe,
};

pub(super) struct RecordingRequest {
    pub(super) target: CaptureTarget,
    pub(super) window_recording: Option<ResolvedWindowRecording>,
    pub(super) include_cursor: bool,
    pub(super) audio: CaptureAudioMode,
    pub(super) fps: u32,
    pub(super) save_path: Option<String>,
}

pub(super) struct CaptureEnvironment<'a> {
    pub(super) output_size: CoreSize,
    pub(super) windows: &'a [WindowSummary],
    pub(super) headless: bool,
}

struct RecordingGeometry {
    region: [i32; 4],
    only_window: Option<WindowId>,
    width: u32,
    height: u32,
    resolved_output_id: Option<OutputId>,
}

fn resolve_recording_geometry(
    target: CaptureTarget,
    window_recording: Option<ResolvedWindowRecording>,
    env: &CaptureEnvironment<'_>,
) -> Result<RecordingGeometry, String> {
    if let Some(win_rec) = window_recording {
        return Ok(RecordingGeometry {
            region: win_rec.logical_region,
            only_window: Some(win_rec.window_id),
            width: win_rec.physical_crop.width.max(2),
            height: win_rec.physical_crop.height.max(2),
            resolved_output_id: Some(win_rec.output_id),
        });
    }
    let (region, only_window) = resolve_target_region(target, env.output_size, env.windows, true)?;
    let width = u32::try_from(region[2].max(2)).unwrap_or(2);
    let height = u32::try_from(region[3].max(2)).unwrap_or(2);
    Ok(RecordingGeometry {
        region,
        only_window,
        width,
        height,
        resolved_output_id: None,
    })
}

pub(super) fn build_hdr10_metadata(
    display_peak_nits: f32,
    display_min_nits: f32,
    max_fall_nits: f32,
) -> Hdr10Metadata {
    Hdr10Metadata {
        display_peak_nits,
        display_min_nits,
        max_fall_nits,
        // Ordered [R, G, B] to match kylver-protocol Hdr10Metadata and AVMasteringDisplayMetadata.
        primaries: [
            [BT2020_PRIMARIES.red.x, BT2020_PRIMARIES.red.y],
            [BT2020_PRIMARIES.green.x, BT2020_PRIMARIES.green.y],
            [BT2020_PRIMARIES.blue.x, BT2020_PRIMARIES.blue.y],
        ],
        white_point: [D65_WHITE.x, D65_WHITE.y],
    }
}

fn build_start_config(
    rec: &ActiveRecording,
    gpu: &RecordingGpuContext,
    preferred: Option<String>,
    ring_format: RecordingRingFormat,
    slots: Vec<kylver_protocol::recorder::SlotLayout>,
) -> RecorderStartConfig {
    let hdr_metadata = rec.is_hdr10.then(|| {
        build_hdr10_metadata(
            rec.display_peak_nits,
            rec.display_min_nits,
            rec.max_fall_nits,
        )
    });
    RecorderStartConfig {
        output_path: rec.output_path.to_string_lossy().into_owned(),
        width: rec.width,
        height: rec.height,
        fps: rec.fps,
        audio: rec.audio,
        is_hdr10: rec.is_hdr10,
        hdr_metadata,
        ring_format,
        slots,
        gpu: gpu.to_recorder_gpu_info(),
        preferred_encoder: preferred,
    }
}

fn apply_fallback_notice(
    tx: &std::sync::mpsc::Sender<AsyncCaptureCompletion>,
    outcome: &mut CaptureActionOutcome,
    note: Option<String>,
) {
    let Some(note) = note else {
        return;
    };
    let _ = tx.send(AsyncCaptureCompletion::Error { message: note });
    if let CaptureActionOutcome::Ok { message, .. } = outcome {
        message.push_str(" [fallback active]");
    }
}

fn build_active_recording(
    session_id: u64,
    target_output_id: OutputId,
    geometry: RecordingGeometry,
    request: &RecordingRequest,
    media: (bool, String, std::path::PathBuf, (f32, f32, f32)),
    ring: RecordingRingState,
    awaiting_ready: bool,
) -> ActiveRecording {
    let (is_hdr10, encoder, output_path, (display_peak_nits, display_min_nits, max_fall_nits)) =
        media;
    let fps = request.fps.clamp(10, 120);
    let started_at = Instant::now();
    ActiveRecording {
        session_id,
        target_output_id,
        target: request.target,
        only_window: geometry.only_window,
        region: geometry.region,
        width: geometry.width,
        height: geometry.height,
        audio: request.audio,
        fps,
        include_cursor: request.include_cursor,
        is_hdr10,
        display_peak_nits,
        display_min_nits,
        max_fall_nits,
        output_path,
        encoder,
        started_at,
        started_at_unix_ms: now_unix_ms(),
        next_frame_at: started_at,
        frame_interval: Duration::from_secs_f64(1.0 / f64::from(fps)),
        frames_written: 0,
        awaiting_ready,
        pending_attach_format: None,
        ring,
        client: None,
    }
}

impl CaptureManager {
    fn want_hdr10_recording(&self) -> bool {
        matches!(
            (self.recording_color_mode, self.recording_output_is_hdr),
            (
                kylver_tokens::hdr::RecordingColorMode::Hdr10
                    | kylver_tokens::hdr::RecordingColorMode::Auto,
                true
            )
        )
    }

    pub fn start_recorder_probe(&mut self) {
        self.probe_generation = self.probe_generation.saturating_add(1).max(1);
        self.probe_state = ProbeState::Pending;
        self.probe_rx = Some(spawn_recorder_probe(
            self.recording_gpu.clone(),
            self.probe_generation,
        ));
    }

    pub fn poll_recorder_probe(&mut self) {
        let Some(rx) = self.probe_rx.as_ref() else {
            return;
        };
        match rx.try_recv() {
            Ok((probe_gen, Ok(result))) if probe_gen == self.probe_generation => {
                self.probe_state = ProbeState::Ready(result);
                self.probe_rx = None;
            }
            Ok((probe_gen, Err(err))) if probe_gen == self.probe_generation => {
                warn!(error = %err, "kylver-recorder --probe failed; will fall back to software MemFd");
                self.probe_state = ProbeState::Failed(err);
                self.probe_rx = None;
            }
            Ok(_) | Err(std::sync::mpsc::TryRecvError::Empty) => {}
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.probe_state = ProbeState::Failed("probe thread exited".to_owned());
                self.probe_rx = None;
            }
        }
    }

    pub(crate) fn take_recorder_ipc_registration(&mut self) -> Option<(u64, std::os::fd::OwnedFd)> {
        let rec = self.active_recording.as_mut()?;
        let fd = rec.client.as_mut()?.take_calloop_fd()?;
        Some((rec.session_id, fd))
    }

    pub(crate) fn active_recording_session_id(&self) -> Option<u64> {
        self.active_recording.as_ref().map(|r| r.session_id)
    }

    pub(crate) fn take_retired_recording_pins(&mut self) -> Vec<RetiredRecordingPin> {
        std::mem::take(&mut self.pending_retired_pins)
    }

    pub(crate) fn take_evicted_recording_buffer_ids(&mut self) -> Vec<ClientBufferId> {
        std::mem::take(&mut self.pending_evicted_buffer_ids)
    }

    pub(crate) fn mark_recording_output_dirty(&mut self, output_id: OutputId) {
        if let Some(rec) = self.active_recording.as_mut()
            && rec.target_output_id == output_id
        {
            rec.ring.mark_full_damage();
        }
    }

    pub(crate) fn mark_recording_output_damage_rects(
        &mut self,
        output_id: OutputId,
        rects: &[PhysicalRect],
    ) {
        if let Some(rec) = self.active_recording.as_mut()
            && rec.target_output_id == output_id
            && rec.only_window.is_none()
        {
            rec.ring.mark_damage_rects(rects);
        }
    }

    pub(crate) fn mark_recording_window_dirty(&mut self, window_id: WindowId) {
        if let Some(rec) = self.active_recording.as_mut()
            && rec.only_window == Some(window_id)
        {
            rec.ring.mark_full_damage();
        }
    }

    pub(crate) fn mark_recording_all_dirty(&mut self) {
        if let Some(rec) = self.active_recording.as_mut() {
            rec.ring.mark_full_damage();
        }
    }

    pub(super) fn start_recording(
        &mut self,
        request: RecordingRequest,
        env: CaptureEnvironment<'_>,
    ) -> Result<CaptureActionOutcome, String> {
        self.start_recording_with_gpu(request, env, None, None)
    }

    pub(super) fn start_recording_with_gpu(
        &mut self,
        request: RecordingRequest,
        env: CaptureEnvironment<'_>,
        capture_ctx: Option<&VulkanCaptureContext>,
        host_ctx: Option<&VulkanHostContext>,
    ) -> Result<CaptureActionOutcome, String> {
        self.poll_recorder_probe();
        if self.active_recording.is_some() {
            return Err("a screen recording is already active".to_owned());
        }
        let geometry = resolve_recording_geometry(request.target, request.window_recording, &env)?;
        let path = recording_path(request.save_path.clone())?;
        let target_output_id = geometry
            .resolved_output_id
            .or(self.recording_target_output_id)
            .unwrap_or(OutputId(1));

        if env.headless {
            let is_hdr10 = self.want_hdr10_recording();
            let rec = build_active_recording(
                self.next_recording_session_id,
                target_output_id,
                geometry,
                &request,
                (
                    is_hdr10,
                    "headless-mock".to_owned(),
                    path,
                    self.recording_mastering_nits,
                ),
                RecordingRingState::headless(),
                false,
            );
            self.next_recording_session_id = self.next_recording_session_id.wrapping_add(1).max(1);
            return Ok(self.active_recording.insert(rec).started_event());
        }

        let want_hdr10 = self.want_hdr10_recording();
        let plan = select_encoder_plan(
            &self.probe_state,
            want_hdr10,
            self.hw_sdr_failed,
            self.hw_hdr10_failed,
        );
        let can_alloc_now = !plan.awaiting_probe
            && (plan.ring_format.is_memfd() || host_ctx.is_some() || capture_ctx.is_some());

        let (ring, awaiting_ready, handshake) = if can_alloc_now {
            let allocated = RecordingRingState::allocate_best(
                plan.ring_format,
                (geometry.width, geometry.height),
                plan.is_hdr10,
                request.include_cursor,
                capture_ctx,
                host_ctx,
            )?;
            (allocated, true, RecorderHandshake::AwaitingReadyDirect)
        } else {
            let preferred = (!plan.awaiting_probe).then(|| plan.encoder.clone());
            (
                RecordingRingState::pending_auto(),
                true,
                RecorderHandshake::AwaitingReadyForAuto {
                    preferred_encoder: preferred,
                },
            )
        };

        let mut rec = build_active_recording(
            self.next_recording_session_id,
            target_output_id,
            geometry,
            &request,
            (
                plan.is_hdr10,
                plan.encoder.clone(),
                path,
                self.recording_mastering_nits,
            ),
            ring,
            awaiting_ready,
        );
        let (layouts, fds) = rec.ring.slot_layouts_and_fds()?;
        let preferred_arg = (!plan.awaiting_probe).then(|| plan.encoder.clone());
        let start_cfg = build_start_config(
            &rec,
            &self.recording_gpu,
            preferred_arg,
            rec.ring.format,
            layouts,
        );
        let client = RecorderClient::spawn(&start_cfg, &fds, handshake)?;
        rec.client = Some(client);

        self.next_recording_session_id = self.next_recording_session_id.wrapping_add(1).max(1);
        let mut outcome = self.active_recording.insert(rec).started_event();
        apply_fallback_notice(&self.async_tx, &mut outcome, plan.fallback_notice);
        Ok(outcome)
    }

    pub(crate) fn poll_recorder_ipc(
        &mut self,
        expected_session: Option<u64>,
        capture_ctx: Option<&VulkanCaptureContext>,
        host_ctx: Option<&VulkanHostContext>,
    ) -> (bool, Vec<CaptureEventPayload>, bool) {
        self.poll_recorder_probe();
        let Some(rec) = self.active_recording.as_mut() else {
            return (false, Vec::new(), false);
        };
        if let Some(expected) = expected_session
            && rec.session_id != expected
        {
            return (false, Vec::new(), false);
        }
        let Some(client) = rec.client.as_mut() else {
            return (false, Vec::new(), false);
        };
        let outcome = client.poll_events();
        let mut events = Vec::new();
        let mut needs_snapshot = false;
        let mut fatal_error: Option<(Option<String>, Option<u64>)> = None;

        for ev in outcome.events {
            match ev {
                RecorderEvent::Ready {
                    encoder,
                    ring_format,
                    fallback_notice,
                    ..
                } => {
                    if let Some(note) = fallback_notice {
                        events.push(CaptureEventPayload::Error { message: note });
                    }
                    if let Err(err) = Self::handle_recorder_ready(
                        rec,
                        &encoder,
                        ring_format,
                        capture_ctx,
                        host_ctx,
                    ) {
                        fatal_error = Some((Some(err), None));
                        break;
                    }
                    needs_snapshot = true;
                }
                RecorderEvent::SlotReleased {
                    slot_idx,
                    frames_written,
                } => {
                    rec.frames_written = frames_written;
                    if let Some(pending) = rec.ring.release_slot(slot_idx as usize) {
                        let (retired, _) = retire_single_submit(pending);
                        self.pending_retired_pins.extend(retired);
                    }
                }
                RecorderEvent::Finished { frames, error, .. } => {
                    fatal_error = Some((error, Some(frames)));
                    break;
                }
                RecorderEvent::Error { message } => {
                    fatal_error = Some((Some(message), None));
                    break;
                }
            }
        }
        if fatal_error.is_none()
            && let Some(disconnect_msg) = outcome.disconnected
        {
            fatal_error = Some((Some(disconnect_msg), None));
        }

        if let Some((err_opt, frames_opt)) = fatal_error {
            let stop_events = self.abort_or_finish_active_recording(err_opt, frames_opt);
            events.extend(stop_events);
            return (false, events, true);
        }
        (true, events, needs_snapshot)
    }

    fn handle_recorder_ready(
        rec: &mut ActiveRecording,
        encoder: &str,
        ring_format: RecordingRingFormat,
        capture_ctx: Option<&VulkanCaptureContext>,
        host_ctx: Option<&VulkanHostContext>,
    ) -> Result<(), String> {
        let Some(client) = rec.client.as_mut() else {
            return Err("recorder client missing on Ready".to_owned());
        };
        match &client.handshake {
            RecorderHandshake::AwaitingReadyForAuto { .. } => {
                rec.encoder = encoder.to_owned();
                let can_alloc =
                    ring_format.is_memfd() || capture_ctx.is_some() || host_ctx.is_some();
                if can_alloc {
                    let ring = RecordingRingState::allocate_best(
                        ring_format,
                        (rec.width, rec.height),
                        rec.is_hdr10,
                        rec.include_cursor,
                        capture_ctx,
                        host_ctx,
                    )?;
                    let (layouts, fds) = ring.slot_layouts_and_fds()?;
                    client.send_attach_slots(ring.format, layouts, &fds)?;
                    rec.ring = ring;
                    rec.awaiting_ready = false;
                    rec.pending_attach_format = None;
                    client.handshake = RecorderHandshake::Streaming;
                } else {
                    rec.pending_attach_format = Some(ring_format);
                }
                Ok(())
            }
            RecorderHandshake::AwaitingReadyDirect => {
                rec.encoder = encoder.to_owned();
                rec.awaiting_ready = false;
                rec.pending_attach_format = None;
                client.handshake = RecorderHandshake::Streaming;
                Ok(())
            }
            RecorderHandshake::Streaming => Ok(()),
        }
    }

    pub(super) fn try_attach_pending_gpu_ring(
        &mut self,
        capture_ctx: Option<&VulkanCaptureContext>,
        host_ctx: Option<&VulkanHostContext>,
    ) -> Result<bool, String> {
        let Some(rec) = self.active_recording.as_mut() else {
            return Ok(false);
        };
        let Some(requested) = rec.pending_attach_format else {
            return Ok(false);
        };
        let ring = RecordingRingState::allocate_best(
            requested,
            (rec.width, rec.height),
            rec.is_hdr10,
            rec.include_cursor,
            capture_ctx,
            host_ctx,
        )?;
        let (layouts, fds) = ring.slot_layouts_and_fds()?;
        let Some(client) = rec.client.as_mut() else {
            return Err("recorder client missing during AttachSlots".to_owned());
        };
        client.send_attach_slots(ring.format, layouts, &fds)?;
        rec.ring = ring;
        rec.awaiting_ready = false;
        rec.pending_attach_format = None;
        client.handshake = RecorderHandshake::Streaming;
        Ok(true)
    }

    fn abort_or_finish_active_recording(
        &mut self,
        error: Option<String>,
        frames_override: Option<u64>,
    ) -> Vec<CaptureEventPayload> {
        let Some(mut rec) = self.active_recording.take() else {
            return Vec::new();
        };
        self.pending_async_recording_sessions.clear();
        let (retired, evicted) = rec.ring.retire(false);
        self.pending_retired_pins.extend(retired);
        self.pending_evicted_buffer_ids.extend(evicted);
        if let Some(client) = rec.client.take() {
            client.shutdown_and_reap(None);
        }
        let path_str = rec.output_path.to_string_lossy().into_owned();
        let duration_ms = u64::try_from(rec.started_at.elapsed().as_millis()).unwrap_or(0);
        let frames = frames_override.unwrap_or(rec.frames_written);
        self.last_recording_path = Some(path_str.clone());

        let mut events = vec![CaptureEventPayload::RecordingStopped {
            path: path_str.clone(),
            duration_ms,
            frames,
            width: rec.width.max(2),
            height: rec.height.max(2),
        }];
        if let Some(err) = error {
            let message = if is_hardware_encoder(&rec.encoder) {
                self.invalidate_failed_hw_encoder_cache(&rec.encoder, rec.is_hdr10);
                let fallback = software_fallback_for_encoder(rec.is_hdr10);
                warn!(
                    path = %path_str,
                    failed_encoder = %rec.encoder,
                    fallback,
                    error = %err,
                    "hardware screen recording failed; invalidated probe cache so next recording falls back to software encoder"
                );
                format!("{err} (will fall back to {fallback} on next recording)")
            } else {
                warn!(path = %path_str, error = %err, "kylver-recorder exited with error");
                err
            };
            events.push(CaptureEventPayload::Error { message });
        }
        events
    }

    pub(super) fn stop_recording(&mut self) -> Result<CaptureActionOutcome, String> {
        let Some(mut rec) = self.active_recording.take() else {
            return Err("no screen recording is currently active".to_owned());
        };
        self.pending_async_recording_sessions.clear();
        let path_str = rec.output_path.to_string_lossy().into_owned();
        let duration_ms = u64::try_from(rec.started_at.elapsed().as_millis()).unwrap_or(0);
        let frames = rec.frames_written;
        let width = rec.width.max(2);
        let height = rec.height.max(2);
        let is_headless = matches!(rec.ring.backend, client::RecordingRingBackend::Headless);

        let (retired, evicted) = rec.ring.retire(false);
        self.pending_retired_pins.extend(retired);
        self.pending_evicted_buffer_ids.extend(evicted);

        if is_headless {
            let _ = fs::write(
                &rec.output_path,
                format!("kylver-headless-recording {width}x{height} frames={frames}\n"),
            );
        } else if let Some(client) = rec.client.take() {
            let final_pts_ns =
                u64::try_from(rec.started_at.elapsed().as_nanos()).unwrap_or(u64::MAX);
            client.shutdown_and_reap(Some(final_pts_ns));
        }

        self.last_recording_path = Some(path_str.clone());
        info!(
            path = %path_str,
            duration_ms,
            frames,
            "stopping native compositor screen recording"
        );
        Ok(CaptureActionOutcome::Ok {
            message: format!("Recording stopped: {path_str}"),
            event: Some(CaptureEventPayload::RecordingStopped {
                path: path_str,
                duration_ms,
                frames,
                width,
                height,
            }),
        })
    }

    pub(crate) fn reset_recording_for_gpu_lost(&mut self) -> Vec<ClientBufferId> {
        self.pending_async_recording_sessions.clear();
        self.pending_retired_pins.clear();
        let mut evicted = std::mem::take(&mut self.pending_evicted_buffer_ids);
        if let Some(mut rec) = self.active_recording.take() {
            let (_dropped, ring_evicted) = rec.ring.retire(true);
            evicted.extend(ring_evicted);
            if let Some(client) = rec.client.take() {
                client.shutdown_and_reap(None);
            }
            let path_str = rec.output_path.to_string_lossy().into_owned();
            let duration_ms = u64::try_from(rec.started_at.elapsed().as_millis()).unwrap_or(0);
            let _ = self
                .async_tx
                .send(AsyncCaptureCompletion::RecordingStopped {
                    path: path_str,
                    duration_ms,
                    frames: rec.frames_written,
                    width: rec.width.max(2),
                    height: rec.height.max(2),
                });
            let _ = self.async_tx.send(AsyncCaptureCompletion::Error {
                message: "GPU reset interrupted screen recording".to_owned(),
            });
        }
        self.probe_generation = self.probe_generation.saturating_add(1).max(1);
        self.probe_state = ProbeState::Pending;
        self.probe_rx = None;
        self.hw_sdr_failed = false;
        self.hw_hdr10_failed = false;
        evicted
    }

    pub(crate) fn stop_recording_for_removed_window(
        &mut self,
        window_id: WindowId,
    ) -> Option<CaptureEventPayload> {
        if !self.is_recording_window(window_id) {
            return None;
        }
        match self.stop_recording() {
            Ok(CaptureActionOutcome::Ok { event, .. }) => event,
            _ => None,
        }
    }

    pub(crate) fn invalidate_failed_hw_encoder_cache(&mut self, encoder: &str, is_hdr10: bool) {
        if !is_hardware_encoder(encoder) {
            return;
        }
        if is_hdr10 {
            self.hw_hdr10_failed = true;
            if let ProbeState::Ready(ref mut probe) = self.probe_state
                && probe.hdr10_encoder.as_deref() == Some(encoder)
            {
                probe.hdr10_encoder = Some("libx265".to_owned());
                probe.hdr10_backend = Some("software".to_owned());
                probe.hdr10_zero_copy = false;
                probe.hdr10_ring_format = Some(RecordingRingFormat::MemFdXbgr2101010);
            }
        } else {
            self.hw_sdr_failed = true;
            if let ProbeState::Ready(ref mut probe) = self.probe_state
                && probe.sdr_encoder == encoder
            {
                probe.sdr_encoder = "libx264".to_owned();
                probe.sdr_backend = "software".to_owned();
                probe.sdr_zero_copy = false;
                probe.sdr_ring_format = RecordingRingFormat::MemFdAbgr8888;
            }
        }
    }

    pub(super) fn retire_active_recording_on_drop(&mut self) {
        self.pending_async_recording_sessions.clear();
        if let Some(mut rec) = self.active_recording.take() {
            let (_retired, _evicted) = rec.ring.retire(false);
            if let Some(client) = rec.client.take() {
                client.shutdown_and_reap(None);
            }
        }
        self.pending_retired_pins.clear();
    }
}

fn retire_single_submit(
    mut pending: client::PendingRingSubmit,
) -> (Option<RetiredRecordingPin>, ()) {
    let sync_fd = pending.release_sync_fd.take().or_else(|| {
        pending
            .submission
            .as_mut()
            .and_then(crate::image_capture::AsyncCaptureSubmission::take_release_sync_fd)
    });
    let Some(sync_fd) = sync_fd else {
        return (None, ());
    };
    use std::os::fd::AsFd as _;
    if matches!(
        crate::syncobj::poll_fd_ready(sync_fd.as_fd(), Some(0)),
        Ok(true)
    ) {
        return (None, ());
    }
    (
        Some(RetiredRecordingPin {
            sync_fd,
            source_pin: pending.source_pin,
            submission: pending.submission,
            planar_pin: pending.planar_pin,
            packed_pin: pending.packed_pin,
        }),
        (),
    )
}

impl ActiveRecording {
    pub(super) fn is_ready_to_submit(&self) -> bool {
        !self.awaiting_ready && self.ring.pending_damage
    }

    fn started_event(&self) -> CaptureActionOutcome {
        let Self {
            width,
            height,
            fps,
            region,
            audio,
            ..
        } = *self;
        let path_str = self.output_path.to_string_lossy().into_owned();
        let encoder = self.encoder.clone();
        info!(
            path = %path_str,
            ?region,
            fps,
            audio = audio.as_str(),
            encoder = %encoder,
            "started native compositor screen recording"
        );

        CaptureActionOutcome::Ok {
            message: format!(
                "Recording started ({encoder}, {width}x{height} @ {fps}fps): {path_str}"
            ),
            event: Some(CaptureEventPayload::RecordingStarted {
                path: path_str,
                region,
                fps,
                audio,
                encoder,
            }),
        }
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
pub(crate) struct RecordingMemFdProbe {
    peer: std::os::unix::net::UnixStream,
    slots: Vec<std::fs::File>,
    width: u32,
    height: u32,
}

#[cfg(test)]
impl RecordingMemFdProbe {
    #[expect(
        unsafe_code,
        reason = "checking UnixStream readability in unit tests without unstable unix_socket_peek uses libc::poll"
    )]
    pub(crate) fn try_recv_frame(&mut self) -> Option<Vec<u8>> {
        use std::{
            io::{Read as _, Seek as _, SeekFrom},
            os::fd::AsRawFd as _,
        };
        let mut pfd = libc::pollfd {
            fd: self.peer.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` points to a valid single `pollfd` struct with an open socket fd.
        let ready = unsafe { libc::poll(&mut pfd, 1, 0) };
        if ready <= 0 || (pfd.revents & libc::POLLIN) == 0 {
            return None;
        }
        self.peer.set_nonblocking(false).ok()?;
        let msg = kylver_protocol::recorder::recv_recorder_msg::<
            kylver_protocol::recorder::RecorderCommand,
        >(&self.peer);
        let _ = self.peer.set_nonblocking(true);
        let (cmd, _fds) = msg.ok()?;
        let kylver_protocol::recorder::RecorderCommand::Frame { slot_idx, .. } = cmd else {
            return None;
        };
        let file = self.slots.get_mut(slot_idx as usize)?;
        file.seek(SeekFrom::Start(0)).ok()?;
        let byte_len = (self.width as usize) * (self.height as usize) * 4;
        let mut frame = vec![0u8; byte_len];
        file.read_exact(&mut frame).ok()?;
        let _ = kylver_protocol::recorder::send_recorder_msg(
            &self.peer,
            &RecorderEvent::SlotReleased {
                slot_idx,
                frames_written: 1,
            },
            &[],
        );
        Some(frame)
    }
}

#[cfg(test)]
impl CaptureManager {
    pub(crate) fn set_probe_state_for_test(&mut self, state: ProbeState) {
        self.probe_state = state;
        self.probe_rx = None;
    }

    pub(crate) fn active_recording_meta_for_test(
        &self,
    ) -> Option<(OutputId, [i32; 4], u32, u32, bool)> {
        self.active_recording
            .as_ref()
            .map(|r| (r.target_output_id, r.region, r.width, r.height, r.is_hdr10))
    }

    pub(crate) fn make_recording_due_for_test(&mut self) {
        if let Some(rec) = self.active_recording.as_mut() {
            rec.next_frame_at = Instant::now();
            rec.ring.mark_full_damage();
        }
    }

    pub(crate) fn replace_recording_memfd_ring_for_test(&mut self) -> RecordingMemFdProbe {
        let rec = self
            .active_recording
            .as_mut()
            .expect("active recording for test");
        let ring = RecordingRingState::allocate_memfd(rec.width, rec.height, rec.is_hdr10)
            .expect("allocate test memfd ring");
        let (_layouts, fds) = ring.slot_layouts_and_fds().expect("export test memfd fds");
        let slots = fds.into_iter().map(std::fs::File::from).collect();
        let (parent, peer) = std::os::unix::net::UnixStream::pair().expect("ipc pair");
        peer.set_nonblocking(true).expect("peer nonblocking");
        rec.ring = ring;
        rec.awaiting_ready = false;
        rec.pending_attach_format = None;
        rec.client = Some(RecorderClient::from_stream_and_child_for_test(
            parent,
            None,
            RecorderHandshake::Streaming,
        ));
        RecordingMemFdProbe {
            peer,
            slots,
            width: rec.width,
            height: rec.height,
        }
    }
}
