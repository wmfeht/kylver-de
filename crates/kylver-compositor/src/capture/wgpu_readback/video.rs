//! Nonblocking recording queue, pacing and readback-to-session matching.

use super::super::ActiveRecording;
use super::{CaptureManager, WgpuCaptureCtx, clamp_region_to_crop};
use crate::backend::scene::StageBRenderOptions;
use kylver_gpu::{CapturePixelFormat, CaptureReadbackResult};
use std::{
    sync::{atomic::Ordering, mpsc},
    time::Instant,
};
use tracing::{debug, warn};

impl WgpuCaptureCtx<'_> {
    pub(super) fn record_if_due(&mut self, manager: &mut CaptureManager, output_dims: (u32, u32)) {
        let Some(rec) = manager.active_recording.as_mut() else {
            return;
        };
        if Instant::now() < rec.next_frame_at {
            return;
        }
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

            rec.next_frame_at = Instant::now() + rec.frame_interval;
            return;
        }
        let opts = StageBRenderOptions {
            include_cursor: rec.include_cursor,
            exclude_capture_ui: true,
            only_window: rec.only_window,
            target_source_key: None,
        };
        let is_hdr10 = rec.is_hdr10;
        let (scene, request) = self.focused_capture(output_dims, crop, opts);
        let start_res = if is_hdr10 {
            scene.start_capture_region_hdr10_async_for_state(request)
        } else {
            scene.start_capture_region_async_for_state(request)
        };
        match start_res {
            Ok(Some(_ticket)) => {
                manager
                    .pending_async_recording_sessions
                    .push_back(rec.session_id);
                rec.next_frame_at = (rec.next_frame_at + rec.frame_interval).max(Instant::now());
                // Opportunistically drain if the copy already finished.
                self.drain_async_wgpu_recording_frames(manager);
            }
            Ok(None) => {
                // All async staging slots are busy: apply backpressure without stalling VSync.
            }
            Err(err) => {
                warn!(error = %err, "video recording wgpu capture frame failed");

                rec.next_frame_at = Instant::now() + rec.frame_interval;
            }
        }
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
    fn send_readback(&self, frame_session: Option<u64>, result: CaptureReadbackResult) {
        let session_matches = frame_session == Some(self.session_id);
        let dims_match = result.width == self.width && result.height == self.height;
        let payload = if self.is_hdr10 {
            let expected_raw = (self.width as usize)
                .saturating_mul(self.height as usize)
                .saturating_mul(4);
            if result.pixel_format != CapturePixelFormat::Rgb10a2Raw
                || result.rgba.len() != expected_raw
            {
                None
            } else {
                Some(unpack_rgb10a2_to_rgba64le(&result.rgba))
            }
        } else {
            let expected_bytes = (self.width as usize)
                .saturating_mul(self.height as usize)
                .saturating_mul(4);
            (result.pixel_format != CapturePixelFormat::Rgb10a2Raw
                && result.rgba.len() == expected_bytes)
                .then_some(result.rgba)
        };
        let Some(frame_bytes) = payload.filter(|_| session_matches && dims_match) else {
            debug!(
                ?frame_session,
                active_session = self.session_id,
                frame_w = result.width,
                frame_h = result.height,
                expected_w = self.width,
                expected_h = self.height,
                is_hdr10 = self.is_hdr10,
                "dropping stale or dimension/format-mismatched async wgpu recording frame"
            );
            return;
        };

        let Some(tx) = &self.frame_tx else {
            return;
        };
        if let Err(mpsc::TrySendError::Disconnected(_)) = tx.try_send(frame_bytes) {
            self.alive.store(false, Ordering::Relaxed);
        }
    }
}

pub(in crate::capture) fn unpack_rgb10a2_to_rgba64le(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len().saturating_mul(2));
    for chunk in raw.as_chunks::<4>().0 {
        let word = u32::from_le_bytes(*chunk);
        let r10 = word & 0x3ff;
        let g10 = (word >> 10) & 0x3ff;
        let b10 = (word >> 20) & 0x3ff;
        let a2 = (word >> 30) & 0x3;
        let r16 = ((r10 << 6) | (r10 >> 4)) as u16;
        let g16 = ((g10 << 6) | (g10 >> 4)) as u16;
        let b16 = ((b10 << 6) | (b10 >> 4)) as u16;
        let a16 = (a2 * 21_845) as u16;
        out.extend_from_slice(&r16.to_le_bytes());
        out.extend_from_slice(&g16.to_le_bytes());
        out.extend_from_slice(&b16.to_le_bytes());
        out.extend_from_slice(&a16.to_le_bytes());
    }
    out
}
