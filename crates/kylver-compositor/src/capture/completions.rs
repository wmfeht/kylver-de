// SPDX-License-Identifier: MIT

use super::{AsyncCaptureCompletion, CaptureManager, KylverState};
use kylver_protocol::ipc::CaptureEventPayload;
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
        let (_, ipc_events, _) = self.poll_recorder_ipc(None, None, None);
        events.extend(ipc_events);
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
            AsyncCaptureCompletion::RecordingStopped {
                path,
                duration_ms,
                frames,
                width,
                height,
            } => {
                self.last_recording_path = Some(path.clone());
                debug!(
                    path = %path,
                    duration_ms,
                    frames,
                    width,
                    height,
                    "screen recording stopped"
                );
                Some(CaptureEventPayload::RecordingStopped {
                    path,
                    duration_ms,
                    frames,
                    width,
                    height,
                })
            }
            AsyncCaptureCompletion::Error { message } => {
                warn!(error = %message, "capture worker error");
                Some(CaptureEventPayload::Error { message })
            }
        }
    }

    fn drain_raw_completions(&mut self) -> Vec<AsyncCaptureCompletion> {
        self.poll_recorder_probe();
        let mut drained = Vec::new();
        while let Ok(msg) = self.async_rx.try_recv() {
            drained.push(msg);
        }
        drained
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
        let (_, ipc_events, _) = self.capture.poll_recorder_ipc(None, None, None);
        events.extend(ipc_events);
        events
    }
}

impl Drop for CaptureManager {
    fn drop(&mut self) {
        self.retire_active_recording_on_drop();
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
