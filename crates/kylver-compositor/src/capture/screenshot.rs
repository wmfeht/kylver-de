// SPDX-License-Identifier: MIT

//! One-shot native capture queue and PNG encoder.

use super::{
    AsyncCaptureCompletion, CaptureActionOutcome, CaptureManager, PendingScreenshot,
    hdr_png::{HdrScreenshotParams, encode_hdr_screenshot_pair, encode_rgba8_png},
};
use kylver_gpu::{CaptureReadbackF16Result, CaptureReadbackResult};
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
            annotate,
            ..
        } = self;
        let CaptureReadbackResult {
            rgba,
            width,
            height,
            ..
        } = frame;
        let _ = thread::Builder::new()
            .name("kylver-png-encode".to_owned())
            .spawn(move || {
                let png_bytes = match encode_rgba8_png(rgba, width, height) {
                    Ok(bytes) => bytes,
                    Err(message) => {
                        let _ = tx.send(AsyncCaptureCompletion::Error { message });
                        return;
                    }
                };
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
                    hdr_path: None,
                    width,
                    height,
                    png_bytes: copy_to_clipboard.then_some(png_bytes),
                    annotate,
                });
            });
    }

    pub(super) fn encode_hdr(
        self,
        f16_frame: CaptureReadbackF16Result,
        sdr_bypass_frame: Option<CaptureReadbackResult>,
        params: HdrScreenshotParams,
        tx: mpsc::Sender<AsyncCaptureCompletion>,
    ) {
        let Self {
            save_path,
            copy_to_clipboard,
            annotate,
            ..
        } = self;
        let width = f16_frame.width;
        let height = f16_frame.height;
        let _ = thread::Builder::new()
            .name("kylver-hdr-png-encode".to_owned())
            .spawn(move || {
                match encode_hdr_screenshot_pair(
                    save_path,
                    &f16_frame,
                    sdr_bypass_frame,
                    params,
                    copy_to_clipboard,
                ) {
                    Ok(encoded) => {
                        let _ = tx.send(AsyncCaptureCompletion::ScreenshotSaved {
                            path: encoded.path.to_string_lossy().into_owned(),
                            hdr_path: encoded.hdr_path.map(|p| p.to_string_lossy().into_owned()),
                            width,
                            height,
                            png_bytes: encoded.clipboard_png,
                            annotate,
                        });
                    }
                    Err(message) => {
                        let _ = tx.send(AsyncCaptureCompletion::Error { message });
                    }
                }
            });
    }
}
