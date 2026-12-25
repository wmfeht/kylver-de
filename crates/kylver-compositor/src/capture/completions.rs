// SPDX-License-Identifier: MIT

//! Worker completions and compositor-thread clipboard publication.

use super::{AsyncCaptureCompletion, CaptureManager, KylverState};
use kylver_protocol::ipc::CaptureEventPayload;
use std::sync::atomic::Ordering;
use tracing::{debug, warn};

impl CaptureManager {
    /// Drains async completion messages from PNG encoder and `ffmpeg` writer threads without
    /// publishing clipboard payloads (reporting `copied_to_clipboard = false` for standalone
    /// manager callers).
    ///
    /// Compositor threads should call [`KylverState::poll_capture_completions`] (which delegates
    /// to [`KylverState::drain_capture_completions`] and publishes PNG screenshots natively via
    /// [`KylverState::publish_compositor_clipboard`]).
    pub fn poll_completions(&mut self) -> Vec<CaptureEventPayload> {
        self.poll_completions_with_clipboard(|_| false)
    }

    /// Drains async completion messages from PNG encoder and `ffmpeg` writer threads, invoking
    /// `publish_clipboard` for any screenshot requesting clipboard publication and reporting the
    /// exact boolean result in [`CaptureEventPayload::ScreenshotSaved::copied_to_clipboard`].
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
                error,
            } => {
                if let Some(err) = error {
                    warn!(path = %path, error = %err, "ffmpeg screen recording exited with error");
                    Some(CaptureEventPayload::Error { message: err })
                } else {
                    self.last_recording_path = Some(path.clone());
                    debug!(
                        path = %path,
                        duration_ms,
                        frames,
                        width,
                        height,
                        "ffmpeg recording file finalized"
                    );
                    None
                }
            }
            AsyncCaptureCompletion::Error { message } => {
                warn!(error = %message, "capture worker error");
                Some(CaptureEventPayload::Error { message })
            }
        }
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
    /// Drains async capture completions on the compositor thread, publishing screenshot PNG bytes
    /// natively via [`Self::publish_compositor_clipboard`] before returning [`CaptureEventPayload`]
    /// notifications for `kylver-shell`.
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
