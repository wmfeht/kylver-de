// SPDX-License-Identifier: MIT

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;

use kylver_core::WindowId;
use kylver_gpu::{CaptureCropRect, CaptureReadbackResult};
use kylver_protocol::automation::ErrorCode;
use smithay::reexports::wayland_server::{Resource, backend::ObjectId};

use super::hdr_png::encode_rgba8_png;
use super::wgpu_readback::WgpuCaptureCtx;
use crate::backend::scene::{SceneCaptureTarget, StageBRenderOptions};
use crate::image_capture::{resolve_window_geometry, unrotated_window_render_target};
use crate::state::KylverState;

pub(crate) enum LiveCaptureOutcome {
    Ready {
        width: u32,
        height: u32,
        png_bytes: Vec<u8>,
        frame_seq: u64,
        structural_revision: u64,
    },
    Failed {
        code: ErrorCode,
        message: String,
    },
}

pub(crate) struct PendingLiveCapture {
    pub(crate) window_id: WindowId,
    pub(crate) region_px: Option<[u32; 4]>,
    pub(crate) expected_surface: ObjectId,
    pub(crate) expected_revision: u64,
    pub(crate) frame_seq: u64,
    pub(crate) max_bytes: usize,
    pub(crate) cancelled: Arc<AtomicBool>,
    pub(crate) tx: mpsc::Sender<LiveCaptureOutcome>,
}

impl PendingLiveCapture {
    pub(super) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub(super) fn fail(self, code: ErrorCode, message: impl Into<String>) {
        let _ = self.tx.send(LiveCaptureOutcome::Failed {
            code,
            message: message.into(),
        });
    }

    fn encode(self, frame: CaptureReadbackResult) {
        let Self {
            frame_seq,
            expected_revision,
            max_bytes,
            cancelled,
            tx,
            ..
        } = self;
        if cancelled.load(Ordering::Acquire) {
            return;
        }
        let CaptureReadbackResult {
            rgba,
            width,
            height,
            ..
        } = frame;
        let _ = thread::Builder::new()
            .name("kylver-live-png".to_owned())
            .spawn(move || {
                let outcome = match encode_rgba8_png(rgba, width, height) {
                    Ok(png_bytes) if png_bytes.len() <= max_bytes => LiveCaptureOutcome::Ready {
                        width,
                        height,
                        png_bytes,
                        frame_seq,
                        structural_revision: expected_revision,
                    },
                    Ok(png_bytes) => LiveCaptureOutcome::Failed {
                        code: ErrorCode::ImageTooLarge,
                        message: format!(
                            "encoded PNG ({} bytes) exceeds limit ({max_bytes} bytes)",
                            png_bytes.len()
                        ),
                    },
                    Err(message) => LiveCaptureOutcome::Failed {
                        code: ErrorCode::Internal,
                        message,
                    },
                };
                let _ = tx.send(outcome);
            });
    }
}

pub(crate) fn validate_live_capture_crop(
    base: CaptureCropRect,
    region_px: Option<[u32; 4]>,
) -> Result<CaptureCropRect, (ErrorCode, String)> {
    let Some([rx, ry, rw, rh]) = region_px else {
        return Ok(base);
    };
    if rw == 0 || rh == 0 {
        return Err((
            ErrorCode::InvalidArgument,
            "region_px width and height must be non-zero".to_owned(),
        ));
    }
    let Some(end_x) = rx.checked_add(rw) else {
        return Err((
            ErrorCode::InvalidArgument,
            "region_px overflows window bounds".to_owned(),
        ));
    };
    let Some(end_y) = ry.checked_add(rh) else {
        return Err((
            ErrorCode::InvalidArgument,
            "region_px overflows window bounds".to_owned(),
        ));
    };
    if end_x > base.width || end_y > base.height {
        return Err((
            ErrorCode::InvalidArgument,
            "region_px exceeds window capture bounds".to_owned(),
        ));
    }
    Ok(CaptureCropRect {
        x: base.x.saturating_add(rx),
        y: base.y.saturating_add(ry),
        width: rw,
        height: rh,
    })
}

fn validate_live_target(
    state: &KylverState,
    req: &PendingLiveCapture,
) -> Result<SceneCaptureTarget, (ErrorCode, String)> {
    if state.core.is_locked() {
        return Err((ErrorCode::SessionLocked, "session is locked".to_owned()));
    }
    if state.shell.protected_visible() {
        return Err((
            ErrorCode::ProtectedSurface,
            "protected shell surface is visible".to_owned(),
        ));
    }
    if state.structural_revision != req.expected_revision {
        return Err((
            ErrorCode::StaleTarget,
            "structural revision changed before capture".to_owned(),
        ));
    }
    let managed = state
        .windows
        .get(&req.window_id)
        .ok_or_else(|| (ErrorCode::NotFound, "window not found".to_owned()))?;
    let surface = managed
        .wl_surface()
        .ok_or_else(|| (ErrorCode::StaleTarget, "window has no surface".to_owned()))?;
    if !surface.is_alive() || surface.id() != req.expected_surface {
        return Err((
            ErrorCode::StaleTarget,
            "window surface changed before capture".to_owned(),
        ));
    }
    if state
        .core
        .window(req.window_id)
        .is_none_or(kylver_core::WindowState::is_hidden)
    {
        return Err((ErrorCode::Blocked, "window is hidden".to_owned()));
    }
    let geom = resolve_window_geometry(state, req.window_id).ok_or_else(|| {
        (
            ErrorCode::Blocked,
            "window has no capturable geometry".to_owned(),
        )
    })?;
    let (spec, base_crop) = unrotated_window_render_target(&geom);
    let crop = validate_live_capture_crop(base_crop, req.region_px)?;
    Ok(SceneCaptureTarget {
        spec,
        crop,
        options: StageBRenderOptions {
            include_cursor: false,
            exclude_capture_ui: true,
            only_window: Some(req.window_id),
            target_source_key: None,
        },
    })
}

impl WgpuCaptureCtx<'_> {
    pub(super) fn live_captures(&mut self, manager: &mut super::CaptureManager) {
        for req in std::mem::take(&mut manager.pending_live_captures) {
            if req.is_cancelled() {
                continue;
            }
            let target = match validate_live_target(self.state, &req) {
                Ok(target) => target,
                Err((code, message)) => {
                    req.fail(code, message);
                    continue;
                }
            };
            let (scene, mut request) = self.capture_request(target);
            // Isolated window captures always render offscreen without reusing the full output.
            request.rendered_output = None;
            match scene.capture_region_sync_for_output(request) {
                Ok(frame) => req.encode(frame),
                Err(err) => req.fail(
                    ErrorCode::Internal,
                    format!("window capture readback failed: {err}"),
                ),
            }
        }
    }
}
