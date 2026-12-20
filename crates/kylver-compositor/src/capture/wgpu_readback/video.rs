// SPDX-License-Identifier: MIT

//! Nonblocking recording queue, pinned target output, pacing, verbatim 4-bpp `x2bgr10le` HDR10
//! forwarding, mid-recording HDR-off finalization, and readback-to-session matching.

use super::super::{
    ActiveRecording, AsyncCaptureCompletion, CaptureActionOutcome, fit_fixed_size_crop,
    logical_rect_to_region,
};
use super::{CaptureManager, WgpuCaptureCtx, clamp_region_to_crop};
use crate::backend::scene::{
    OutputRenderTargetSpec, SceneCaptureTarget, StageBRenderOptions, output_id_is_hdr,
};
use kylver_core::OutputId;
use kylver_gpu::{CaptureCropRect, CapturePixelFormat, CaptureReadbackResult};
use std::{
    sync::{atomic::Ordering, mpsc},
    time::Instant,
};
use tracing::{debug, info, warn};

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
    if win.stashed {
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
            "skipping async wgpu window recording frame: output smaller than recording pipe"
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
    // Skip queueing a frame if output resized smaller than the active ffmpeg pipe dims.
    if crop.width != rec.width || crop.height != rec.height {
        debug!(
            expected_w = rec.width,
            expected_h = rec.height,
            crop_w = crop.width,
            crop_h = crop.height,
            "skipping async wgpu recording frame due to output/recording dimension mismatch"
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

impl WgpuCaptureCtx<'_> {
    /// Cleanly finalizes an active HDR10 recording if HDR was turned off on its pinned target
    /// output mid-session, preventing SDR bytes from entering an `x2bgr10le` PQ10 pipe.
    pub(super) fn finalize_hdr10_if_output_turned_sdr(
        &mut self,
        manager: &mut CaptureManager,
    ) -> bool {
        finalize_hdr10_if_output_turned_sdr(self.state, manager)
    }

    pub(super) fn record_if_due(
        &mut self,
        manager: &mut CaptureManager,
        fallback_dims: (u32, u32),
    ) -> bool {
        let Some(rec) = manager.active_recording.as_ref() else {
            return false;
        };
        if Instant::now() < rec.next_frame_at {
            return false;
        }
        let (target_spec, crop, needs_snapshot) =
            match apply_recording_frame_target(self.state, manager, fallback_dims) {
                PreparedRecordingFrame::Ready {
                    spec,
                    crop,
                    needs_snapshot,
                } => (spec, crop, needs_snapshot),
                PreparedRecordingFrame::Skip => return false,
                PreparedRecordingFrame::StoppedNeedsSnapshot => return true,
            };
        let Some(rec) = manager.active_recording.as_ref() else {
            return needs_snapshot;
        };
        let target_oid = rec.target_output_id;
        let session_id = rec.session_id;
        let frame_interval = rec.frame_interval;
        let opts = StageBRenderOptions {
            include_cursor: rec.include_cursor,
            exclude_capture_ui: true,
            only_window: rec.only_window,
            target_source_key: None,
        };
        let is_hdr10 = rec.is_hdr10;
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
                manager
                    .pending_async_recording_sessions
                    .push_back(session_id);
                if let Some(rec) = manager.active_recording.as_mut() {
                    rec.next_frame_at = (rec.next_frame_at + frame_interval).max(Instant::now());
                }
                // Opportunistically drain if the copy already finished.
                self.drain_async_wgpu_recording_frames(manager);
            }
            Ok(None) => {
                // All async staging slots are busy: apply backpressure without stalling VSync.
            }
            Err(err) => {
                warn!(error = %err, "video recording wgpu capture frame failed");
                if let Some(rec) = manager.active_recording.as_mut() {
                    rec.next_frame_at = Instant::now() + frame_interval;
                }
            }
        }
        needs_snapshot
    }

    pub(super) fn drain_async_wgpu_recording_frames(&mut self, manager: &mut CaptureManager) {
        let readback = &mut self.scene.capture_readback;
        if readback.in_flight_count() == 0 {
            manager.pending_async_recording_sessions.clear();
            return;
        }
        let ctx = self.panel_host.context();
        loop {
            match readback.try_poll_ready(ctx) {
                Ok(Some(result)) => {
                    let session = manager.pending_async_recording_sessions.pop_front();
                    if let Some(rec) = &manager.active_recording {
                        rec.send_readback(session, result);
                    }
                }
                Ok(None) => break,
                Err(err) => {
                    let _ = manager.pending_async_recording_sessions.pop_front();
                    warn!(error = %err, "non-blocking wgpu recording capture poll failed");
                    break;
                }
            }
        }

        if readback.in_flight_count() == 0 {
            manager.pending_async_recording_sessions.clear();
        }
    }
}

impl ActiveRecording {
    pub(in crate::capture) fn send_readback(
        &self,
        frame_session: Option<u64>,
        result: CaptureReadbackResult,
    ) {
        let expected_bytes = (self.width as usize)
            .saturating_mul(self.height as usize)
            .saturating_mul(4);
        let session_matches = frame_session == Some(self.session_id);
        let format_matches = if self.is_hdr10 {
            result.pixel_format == CapturePixelFormat::Rgb10a2Raw
        } else {
            result.pixel_format != CapturePixelFormat::Rgb10a2Raw
        };
        let dims_match = result.width == self.width
            && result.height == self.height
            && result.rgba.len() == expected_bytes;
        if !session_matches || !format_matches || !dims_match {
            debug!(
                ?frame_session,
                active_session = self.session_id,
                frame_w = result.width,
                frame_h = result.height,
                expected_w = self.width,
                expected_h = self.height,
                is_hdr10 = self.is_hdr10,
                ?result.pixel_format,
                "dropping stale or dimension/format-mismatched async wgpu recording frame"
            );
            return;
        }

        let Some(tx) = &self.frame_tx else {
            return;
        };
        // Verbatim 4-bpp bytes: RGBA8 for SDR, raw little-endian x2bgr10le for HDR10.
        if let Err(mpsc::TrySendError::Disconnected(_)) = tx.try_send(result.rgba) {
            self.alive.store(false, Ordering::Relaxed);
        }
    }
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
    /// Runs the non-GPU recording decision/finalization step mirroring
    /// `process_wgpu_captures_for_output` (moving `self.capture` out and pushing a snapshot only
    /// after restoring it). Returns `true` when the frame target is ready to render.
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
