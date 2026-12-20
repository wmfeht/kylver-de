// SPDX-License-Identifier: MIT

//! Deterministic CPU-only capture pass.

use super::{CaptureManager, KylverState, ScreencopyFrameSpec};
use crate::output_registry::OutputRegistry;
use kylver_gpu::{CaptureReadbackResult, OutputTransform};
use smithay::{
    reexports::wayland_server::protocol::wl_buffer::WlBuffer, wayland::dmabuf::get_dmabuf,
};
use std::time::Instant;
use tracing::{debug, warn};

impl KylverState {
    /// Executes pending headless screenshots, `zwlr_screencopy` frames (validating active
    /// `wl_output` liveness), `ext-image-copy-capture-v1` frames, and recording ticks in
    /// `--backend headless`.
    pub fn process_headless_captures(&mut self) {
        if self.core.is_locked() {
            if let Some(ev) = self.capture.abort_all_for_session_lock() {
                self.shell.send_capture_event(&ev);
            }
            self.image_capture.abort_all_for_session_lock();
            self.sync_x11_hidden_states();
            return;
        }
        let prev_rec = self.capture.active_recording_window();
        let mut capture = std::mem::take(&mut self.capture);
        capture.process_headless_captures_with_outputs(Some(&self.outputs));
        self.capture = capture;
        self.process_headless_image_copy_captures();
        if self.capture.active_recording_window() != prev_rec {
            self.sync_x11_hidden_states();
        }
    }
}

impl CaptureManager {
    /// Executes pending screenshots, `zwlr_screencopy` frames, and recording ticks deterministically
    /// in `--backend headless` (without a Vulkan/GPU context).
    pub fn process_headless_captures(&mut self) {
        self.process_headless_captures_with_outputs(None);
    }

    fn process_headless_captures_with_outputs(&mut self, outputs: Option<&OutputRegistry>) {
        if !self.has_work_due() {
            return;
        }

        let screenshots = std::mem::take(&mut self.pending_screenshots);
        for req in screenshots {
            let frame = synthetic_capture(req.region);
            req.encode(frame, self.async_tx.clone());
        }
        self.for_each_ready_frame(
            |_| true,
            |spec, buffer| spec.fulfill_headless(buffer, outputs),
        );
        if let Some(rec) = self.active_recording.as_mut()
            && Instant::now() >= rec.next_frame_at
        {
            let w = u32::try_from(rec.region[2].max(2)).unwrap_or(2);
            let h = u32::try_from(rec.region[3].max(2)).unwrap_or(2);
            let now = Instant::now();
            rec.next_frame_at = (rec.next_frame_at + rec.frame_interval).max(now);
            if let Some(tx) = &rec.frame_tx {
                let _ = tx.try_send(synthetic_rgba_frame(w, h));
            }
        }
    }
}

impl ScreencopyFrameSpec {
    fn fulfill_headless(&self, buffer: &WlBuffer, outputs: Option<&OutputRegistry>) {
        if let Some(registry) = outputs
            && registry.get(self.target_output_id).is_none_or(|out| {
                !out.is_independent()
                    || (out.info.width.max(1), out.info.height.max(1)) != self.output_size
                    || OutputTransform::from_quarter_turns(out.info.transform)
                        != self.output_transform
            })
        {
            debug!(
                output = %self.target_output_name,
                "failing headless zwlr_screencopy frame: target output is no longer active or changed geometry/transform"
            );
            self.resource.failed();
            return;
        }
        if get_dmabuf(buffer).is_ok() {
            warn!(
                output = %self.target_output_name,
                "rejecting DMA-BUF zwlr_screencopy buffer in headless mode without GPU context"
            );
            self.resource.failed();
            return;
        }

        self.fulfill_shm(buffer, &synthetic_capture(self.region));
    }
}

fn synthetic_capture(region: [i32; 4]) -> CaptureReadbackResult {
    let width = u32::try_from(region[2].max(1)).unwrap_or(1);
    let height = u32::try_from(region[3].max(1)).unwrap_or(1);
    CaptureReadbackResult {
        width,
        height,
        rgba: synthetic_rgba_frame(width, height),
        pixel_format: kylver_gpu::CapturePixelFormat::Rgba8Opaque,
    }
}

pub(crate) fn synthetic_rgba_frame(width: u32, height: u32) -> Vec<u8> {
    // Dark slate background matching `kylver-tokens` `surface.base` defaults.
    const HEADLESS_BG_RGB: [u8; 3] = [15, 18, 26];
    let mut rgba = vec![0_u8; (width as usize) * (height as usize) * 4];
    for px in rgba.as_chunks_mut::<4>().0 {
        px[0] = HEADLESS_BG_RGB[0];
        px[1] = HEADLESS_BG_RGB[1];
        px[2] = HEADLESS_BG_RGB[2];
        px[3] = 255;
    }
    rgba
}
