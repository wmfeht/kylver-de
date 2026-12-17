// SPDX-License-Identifier: MIT

//! One-shot native capture queue and PNG encoder.

use super::{AsyncCaptureCompletion, CaptureActionOutcome, CaptureManager, PendingScreenshot};
use image::{ImageBuffer, ImageFormat, Rgba};
use kylver_gpu::CaptureReadbackResult;
use std::{fs, sync::mpsc, thread};
use tracing::info;

impl CaptureManager {
    pub(super) fn queue_screenshot(&mut self, request: PendingScreenshot) -> CaptureActionOutcome {
        let PendingScreenshot {
            region,
            include_cursor,
            copy_to_clipboard,
            ..
        } = request;
        let path_str = request.save_path.to_string_lossy().into_owned();
        self.pending_screenshots.push(request);
        info!(
            path = %path_str,
            ?region,
            include_cursor,
            copy_to_clipboard,
            "queued native compositor screenshot"
        );
        CaptureActionOutcome::Ok {
            message: format!("Screenshot queued: {path_str}"),
            event: None,
        }
    }
}

impl PendingScreenshot {
    pub(super) fn encode(
        self,
        frame: CaptureReadbackResult,
        tx: mpsc::Sender<AsyncCaptureCompletion>,
    ) {
        let Self {
            save_path,
            copy_to_clipboard,
            ..
        } = self;
        let CaptureReadbackResult {
            rgba,
            width,
            height,
        } = frame;
        let _ = thread::Builder::new()
            .name("kylver-png-encode".to_owned())
            .spawn(move || {
                let Some(img) = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(width, height, rgba)
                else {
                    let _ = tx.send(AsyncCaptureCompletion::Error {
                        message: "screenshot buffer size mismatch".to_owned(),
                    });
                    return;
                };
                let mut png_bytes = Vec::new();
                if let Err(err) =
                    img.write_to(&mut std::io::Cursor::new(&mut png_bytes), ImageFormat::Png)
                {
                    let _ = tx.send(AsyncCaptureCompletion::Error {
                        message: format!("failed to encode PNG screenshot: {err}"),
                    });
                    return;
                }
                if let Err(err) = fs::write(&save_path, &png_bytes) {
                    let _ = tx.send(AsyncCaptureCompletion::Error {
                        message: format!(
                            "failed to write screenshot to {}: {err}",
                            save_path.display()
                        ),
                    });
                    return;
                }
                let _ = tx.send(AsyncCaptureCompletion::ScreenshotSaved {
                    path: save_path.to_string_lossy().into_owned(),
                    width,
                    height,
                    png_bytes: copy_to_clipboard.then_some(png_bytes),
                });
            });
    }
}
