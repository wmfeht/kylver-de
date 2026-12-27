// SPDX-License-Identifier: MIT

use super::{AsyncCaptureCompletion, CaptureManager, KylverState};
use kylver_protocol::ipc::CaptureEventPayload;
use std::sync::atomic::Ordering;
use tracing::{debug, warn};

impl CaptureManager {
    pub fn poll_completions(&mut self) -> Vec<CaptureEventPayload> {
        self.poll_completions_with_clipboard(|_| false)
    }

    pub fn poll_completions_with_clipboard<F>(
        &mut self,
        mut publish_clipboard: F,
    ) -> Vec<CaptureEventPayload>
    where
        F: FnMut(Vec<u8>) -> bool,
    {
        let mut events = Vec::new();
        for mut msg in self.drain_raw_completions() {
            let copied = msg.publish_png(&mut publish_clipboard);
            if let Some(event) = self.finish_capture(msg, copied) {
                events.push(event);
            }
        }
        events
    }

    fn finish_capture(
        &mut self,
        msg: AsyncCaptureCompletion,
        copied_to_clipboard: bool,
    ) -> Option<CaptureEventPayload> {
        match msg {
            AsyncCaptureCompletion::ScreenshotSaved {
                path,
                hdr_path,
                width,
                height,
                annotate,
                ..
            } => {
                self.last_screenshot_path = Some(path.clone());
                Some(CaptureEventPayload::ScreenshotSaved {
                    path,
                    hdr_path,
                    width,
                    height,
                    copied_to_clipboard,
                    annotate,
                })
            }
            AsyncCaptureCompletion::RecordingFinished {
                path,
                duration_ms,
                frames,
                width,
                height,
                encoder,
                is_hdr10,
                error,
            } => self.finish_recording_completion(
                (path, encoder, is_hdr10),
                (duration_ms, frames, width, height),
                error,
            ),
            AsyncCaptureCompletion::Error { message } => {
                warn!(error = %message, "capture worker error");
                Some(CaptureEventPayload::Error { message })
            }
        }
    }

    fn finish_recording_completion(
        &mut self,
        (path, encoder, is_hdr10): (String, String, bool),
        (duration_ms, frames, width, height): (u64, u64, u32, u32),
        error: Option<String>,
    ) -> Option<CaptureEventPayload> {
        let Some(err) = error else {
            self.last_recording_path = Some(path.clone());
            debug!(
                path = %path,
                duration_ms,
                frames,
                width,
                height,
                "ffmpeg recording file finalized"
            );
            return None;
        };
        let message = if super::recording::ffmpeg::is_vaapi_encoder(&encoder) {
            self.clear_failed_vaapi_encoder_cache(&encoder, is_hdr10);
            let fallback = super::recording::ffmpeg::software_fallback_for_encoder(is_hdr10);
            warn!(
                path = %path,
                failed_encoder = %encoder,
                fallback,
                error = %err,
                "VAAPI screen recording failed at runtime; disabled VAAPI for this GPU so next recording falls back to software encoder"
            );
            format!("{err} (will fall back to {fallback} on next recording)")
        } else {
            warn!(path = %path, error = %err, "ffmpeg screen recording exited with error");
            err
        };
        Some(CaptureEventPayload::Error { message })
    }

    fn drain_raw_completions(&mut self) -> Vec<AsyncCaptureCompletion> {
        // Check if active recording process exited prematurely.
        if self
            .active_recording
            .as_ref()
            .is_some_and(|rec| !rec.alive.load(Ordering::Relaxed))
        {
            self.join_recording();
        }

        let mut drained = Vec::new();
        while let Ok(msg) = self.async_rx.try_recv() {
            drained.push(msg);
        }
        drained
    }

    fn join_recording(&mut self) {
        if let Some(mut rec) = self.active_recording.take() {
            drop(rec.frame_tx.take());
            if let Some(worker) = rec.worker.take() {
                let _ = worker.join();
            }
        }
    }
}

impl KylverState {
    pub fn drain_capture_completions(&mut self) -> Vec<CaptureEventPayload> {
        let raw = self.capture.drain_raw_completions();
        let mut events = Vec::with_capacity(raw.len());
        for mut msg in raw {
            let copied = !self.capture_blocked()
                && msg.publish_png(|bytes| {
                    self.publish_compositor_clipboard(vec![("image/png".to_owned(), bytes)])
                });
            let event = self.capture.finish_capture(msg, copied);
            if let Some(event) = event {
                events.push(event);
            }
        }
        events
    }
}

impl Drop for CaptureManager {
    fn drop(&mut self) {
        self.join_recording();
    }
}

impl AsyncCaptureCompletion {
    fn publish_png(&mut self, publish: impl FnOnce(Vec<u8>) -> bool) -> bool {
        match self {
            Self::ScreenshotSaved { png_bytes, .. } => png_bytes.take().is_some_and(publish),
            _ => false,
        }
    }
}
