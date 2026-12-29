// SPDX-License-Identifier: MIT

use super::{
    AsyncCaptureCompletion, CaptureManager, FrozenCapturePhase, KylverState, PendingScreenshot,
    hdr_png::HdrScreenshotParams, region::clamp_region_to_crop,
};
use crate::backend::scene::{
    CaptureRequest, FrozenScreenshot, OutputRenderTargetSpec, SceneCaptureTarget,
    StageBRenderOptions, StageBSceneHost, output_id_is_hdr, resolve_output_hdr_calibration,
    window_is_native_hdr,
};
use kylver_core::OutputId;
use kylver_gpu::wgpu;
use kylver_gpu::{
    CaptureCropRect, CaptureReadbackF16Result, CaptureReadbackResult, GpuError, MemfdPanelHost,
};
use kylver_protocol::ipc::CaptureOverlayMode;
use kylver_tokens::hdr::ScreenshotColorMode;
use std::time::Instant;
use tracing::warn;

pub(super) mod frames;
pub(super) mod video;

pub(super) struct WgpuCaptureCtx<'a> {
    pub(super) state: &'a mut KylverState,
    pub(super) scene: &'a mut StageBSceneHost,
    pub(super) panel_host: &'a mut MemfdPanelHost,
    pub(super) rendered_output_id: Option<OutputId>,
    pub(super) rendered_output: Option<(&'a wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
    pub(super) include_software_cursor: bool,
    pub(super) process_primary_work: bool,
    pub(super) explicit_sync: Option<&'a mut kylver_gpu::ExplicitSyncPool>,
    pub(super) source_surface: Option<kylver_gpu::CaptureSourceSurface<'a>>,
    pub(super) hdr_pin: Option<std::sync::Arc<kylver_gpu::ExportedHdrSceneSlot>>,
}

impl WgpuCaptureCtx<'_> {
    pub(super) fn process(&mut self, manager: &mut CaptureManager) -> bool {
        let evicted = manager.take_evicted_recording_buffer_ids();
        self.scene.evict_recording_targets(&evicted);
        if self.process_primary_work {
            self.drain_async_wgpu_recording_frames(manager);
        }
        if self.state.capture_blocked() {
            self.abort_for_lock(manager);
            return false;
        }
        let mut needs_snapshot = self.attach_pending_recording_ring(manager);
        if self.process_primary_work && manager.has_pending_freeze() {
            self.freeze_overlay(manager);
        }
        let out_size = self.state.core.output_size();
        let out_w = u32::try_from(out_size.width.max(1)).unwrap_or(1);
        let out_h = u32::try_from(out_size.height.max(1)).unwrap_or(1);
        let output_dims = (out_w, out_h);

        if self.process_primary_work {
            self.screenshots(manager, output_dims);
            self.live_captures(manager);
            self.release_overlay(manager);
        }
        let primary = self.process_primary_work;
        let output = self.rendered_output_id;
        manager.for_each_ready_frame(
            |id| primary || output == Some(id),
            |spec, buffer| self.copy_frame(spec, buffer),
        );
        if primary {
            if self.finalize_hdr10_if_output_turned_sdr(manager) {
                return true;
            }
            let (rec_snapshot, _) = self.record_if_due(manager, output_dims);
            return needs_snapshot || rec_snapshot;
        }
        if output.is_some_and(|oid| manager.has_recording_due_for_output(oid)) {
            let (rec_snapshot, _) = self.record_if_due(manager, output_dims);
            needs_snapshot |= rec_snapshot;
        }
        needs_snapshot
    }

    fn abort_for_lock(&mut self, manager: &mut CaptureManager) {
        self.scene.clear_frozen_frames();
        if let Some(ev) = manager.abort_all_for_session_lock() {
            self.state.shell.send_capture_event(&ev);
        }
    }

    // Snapshot before opening the overlay so popovers, menus and Overview survive focus loss.
    fn freeze_overlay(&mut self, manager: &mut CaptureManager) {
        let state = &mut *self.state;
        let scene = &mut *self.scene;
        let panel_host = &mut *self.panel_host;
        let open_overlay_on_fallback = matches!(
            manager.frozen_phase,
            FrozenCapturePhase::PendingFreeze {
                open_overlay_after_freeze: true,
            }
        );
        match scene.capture_frozen_frames_for_state(state, panel_host) {
            Ok(()) => {
                let open_overlay =
                    manager.mark_frozen(state.shell.is_capture_overlay_visible(), Instant::now());

                open_overlay_if_requested(state, open_overlay);
                state.needs_redraw = true;
            }
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to snapshot frozen screenshot frame; falling back to live overlay"
                );
                manager.clear_freeze_immediately();
                scene.clear_frozen_frames();

                open_overlay_if_requested(state, open_overlay_on_fallback);
            }
        }
    }

    fn release_overlay(&mut self, manager: &mut CaptureManager) {
        let state = &mut *self.state;
        if !manager.should_release_frozen_textures(
            state.shell.is_capture_overlay_visible(),
            state.shell.is_connected(),
            Instant::now(),
        ) {
            return;
        }
        manager.clear_freeze_immediately();
        if self.scene.clear_frozen_frames() {
            state.needs_redraw = true;
        }
    }

    fn screenshots(&mut self, manager: &mut CaptureManager, dims: (u32, u32)) {
        for req in std::mem::take(&mut manager.pending_screenshots) {
            let use_frozen = req.only_window.is_none() && manager.is_frozen();
            let output_id = self.state.core.focused_output();
            if output_id_is_hdr(self.state, output_id) {
                self.handle_hdr_screenshot(req, dims, use_frozen, output_id, manager);
                continue;
            }
            match self.read_screenshot(&req, dims, use_frozen) {
                Ok(result) => req.encode(result, manager.async_tx.clone()),
                Err(err) => {
                    let _ = manager.async_tx.send(AsyncCaptureCompletion::Error {
                        message: format!("wgpu screenshot capture failed: {err}"),
                    });
                }
            }
        }
    }

    fn hdr_screenshot_params(&self, output_id: OutputId) -> HdrScreenshotParams {
        let capture_cfg = self.state.hdr_store.capture();
        let (cal, sdr_default, _, sdr_white_nits) =
            resolve_output_hdr_calibration(self.state, output_id);
        HdrScreenshotParams {
            mode: capture_cfg.screenshot_mode,
            sdr_white_nits,
            sdr_oetf: sdr_default.eotf,
            display_peak_nits: cal.effective_peak_nits,
            display_min_nits: cal.min_luminance_nits,
        }
    }

    fn handle_hdr_screenshot(
        &mut self,
        req: PendingScreenshot,
        dims: (u32, u32),
        use_frozen: bool,
        output_id: OutputId,
        manager: &CaptureManager,
    ) {
        let params = self.hdr_screenshot_params(output_id);
        let bypass_sdr_window = req.only_window.is_some_and(|wid| {
            self.state
                .hdr_store
                .capture()
                .bypass_sdr_to_hdr_on_window_capture
                && !window_is_native_hdr(self.state, wid, output_id)
        });
        if params.mode == ScreenshotColorMode::SdrOnly && bypass_sdr_window {
            match self.read_screenshot(&req, dims, false) {
                Ok(result) => req.encode(result, manager.async_tx.clone()),
                Err(err) => {
                    let _ = manager.async_tx.send(AsyncCaptureCompletion::Error {
                        message: format!("wgpu SDR-bypass screenshot failed: {err}"),
                    });
                }
            }
            return;
        }
        let f16_frame = match self.read_screenshot_f16(&req, dims, use_frozen) {
            Ok(f) => f,
            Err(err) => {
                let _ = manager.async_tx.send(AsyncCaptureCompletion::Error {
                    message: format!("wgpu HDR screenshot capture failed: {err}"),
                });
                return;
            }
        };
        let sdr_bypass = if params.mode == ScreenshotColorMode::Both && bypass_sdr_window {
            let crop = clamp_region_to_crop(req.region, dims.0, dims.1);
            let opts = StageBRenderOptions {
                include_cursor: req.include_cursor,
                exclude_capture_ui: true,
                only_window: req.only_window,
                target_source_key: None,
            };
            let (scene, request) = self.focused_capture(dims, crop, opts);
            match scene.capture_sdr_bypass_window_sync(request) {
                Ok(r) => Some(r),
                Err(err) => {
                    let _ = manager.async_tx.send(AsyncCaptureCompletion::Error {
                        message: format!("wgpu SDR-bypass companion capture failed: {err}"),
                    });
                    return;
                }
            }
        } else {
            None
        };
        req.encode_hdr(f16_frame, sdr_bypass, params, manager.async_tx.clone());
    }

    fn read_screenshot_f16(
        &mut self,
        req: &PendingScreenshot,
        output_dims: (u32, u32),
        frozen: bool,
    ) -> Result<CaptureReadbackF16Result, GpuError> {
        let crop = clamp_region_to_crop(req.region, output_dims.0, output_dims.1);
        if frozen
            && let Some(result) = self.scene.read_frozen_screenshot_f16_sync(
                self.panel_host,
                FrozenScreenshot {
                    output_id: self.state.core.focused_output(),
                    logical_output_dims: output_dims,
                    crop,
                    include_cursor: req.include_cursor,
                },
            )
        {
            return result;
        }
        let opts = StageBRenderOptions {
            include_cursor: req.include_cursor,
            exclude_capture_ui: true,
            only_window: req.only_window,
            target_source_key: None,
        };
        let (scene, request) = self.focused_capture(output_dims, crop, opts);
        scene.capture_region_f16_sync_for_output(request)
    }

    pub(super) fn capture_request(
        &mut self,
        target: SceneCaptureTarget,
    ) -> (&mut StageBSceneHost, CaptureRequest<'_>) {
        let request = CaptureRequest {
            state: self.state,
            panel_host: self.panel_host,
            rendered_output: self.rendered_output,
            rendered_output_id: self.rendered_output_id,
            rendered_has_cursor: self.include_software_cursor,
            target,
        };
        (self.scene, request)
    }

    fn focused_capture(
        &mut self,
        output_dims: (u32, u32),
        crop: CaptureCropRect,
        options: StageBRenderOptions,
    ) -> (&mut StageBSceneHost, CaptureRequest<'_>) {
        let output_id = self.state.core.focused_output();
        let rendered_output_id = self.rendered_output_id;
        let (scene, mut request) = self.capture_request(SceneCaptureTarget {
            spec: OutputRenderTargetSpec::unscaled(output_id, output_dims),
            crop,
            options,
        });
        // Preserve the real rendered output ID on multi-monitor setups so a secondary output's
        // rendered texture is never misattributed to the focused output.
        request.rendered_output_id = rendered_output_id.or(Some(output_id));
        (scene, request)
    }

    fn read_screenshot(
        &mut self,
        req: &PendingScreenshot,
        output_dims: (u32, u32),
        frozen: bool,
    ) -> Result<CaptureReadbackResult, GpuError> {
        let crop = clamp_region_to_crop(req.region, output_dims.0, output_dims.1);
        if frozen
            && let Some(result) = self.scene.read_frozen_screenshot_sync(
                self.panel_host,
                FrozenScreenshot {
                    output_id: self.state.core.focused_output(),
                    logical_output_dims: output_dims,
                    crop,
                    include_cursor: req.include_cursor,
                },
            )
        {
            return result;
        }
        let opts = StageBRenderOptions {
            include_cursor: req.include_cursor,
            exclude_capture_ui: true,
            only_window: req.only_window,
            target_source_key: None,
        };

        let (scene, request) = self.focused_capture(output_dims, crop, opts);
        scene.capture_region_sync_for_output(request)
    }
}

fn open_overlay_if_requested(state: &mut KylverState, open_overlay: bool) {
    if open_overlay && state.shell.is_connected() {
        let args_json = serde_json::json!({
            "mode": CaptureOverlayMode::Screenshot.as_str()
        })
        .to_string();
        state.shell.send_capture_command("overlay", &args_json);
    }
}
