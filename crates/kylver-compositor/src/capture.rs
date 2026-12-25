// SPDX-License-Identifier: MIT

//! Native compositor screen/video capture engine and `zwlr_screencopy_manager_v1` protocol server.
//!
//! Provides two complementary capture paths sharing a single Stage B `wgpu` capture pipeline
//! ([`kylver_gpu::DmabufCaptureBlitter`] for zero-copy GPU-to-DMA-BUF blits and
//! [`kylver_gpu::AsyncCaptureReadback`] for `wl_shm` / PNG / video readback, plus a deterministic
//! headless fallback for integration tests):
//! - **Native Kylver capture:** PNG screenshots (encoded on a worker thread and published directly
//!   to the compositor Wayland clipboard via [`KylverState::publish_compositor_clipboard`] with
//!   zero external `wl-copy` dependency) and hardware-accelerated H.264 MP4 recordings (`ffmpeg`
//!   with `h264_nvenc` → `h264_vaapi` → `libx264` auto-detection and optional PipeWire/PulseAudio
//!   system/microphone audio).
//! - **Standard `zwlr_screencopy_manager_v1` (v3):** Lets privileged unsandboxed Wayland utilities
//!   (`grim`, color pickers, recorders) capture specific Kylver `wl_output`s and regions via
//!   zero-copy `linux_dmabuf` (on hardware Vulkan) or `wl_shm`.

use crate::{backend::scene::StageBSceneHost, state::KylverState};
use kylver_core::{OutputId, Size as CoreSize, WindowId};
use kylver_gpu::{MemfdPanelHost, OutputTransform};
use kylver_protocol::ipc::{
    CaptureAction, CaptureAudioMode, CaptureEventPayload, CaptureOverlayMode, CaptureTarget,
    WindowSummary,
};
use smithay::reexports::{
    wayland_protocols_wlr::screencopy::v1::server::{
        zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
        zwlr_screencopy_manager_v1::{self, ZwlrScreencopyManagerV1},
    },
    wayland_server::{
        Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New,
        protocol::wl_buffer::WlBuffer,
    },
};
use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

mod completions;
mod frozen;
mod hdr_png;
mod headless;
mod live;
mod lock_abort;
mod paths;
mod recording;
mod region;
mod screencopy;
mod screenshot;
mod shm;
mod status;
mod wgpu_readback;

pub use frozen::FrozenCapturePhase;
#[cfg(test)]
pub(crate) use headless::{is_headless_placeholder_rgba, synthetic_capture_origin};
pub(crate) use headless::{reject_headless_placeholder_evidence, synthetic_rgba_frame};
pub(crate) use live::{LiveCaptureOutcome, PendingLiveCapture, validate_live_capture_crop};
use recording::{CaptureEnvironment, RecordingRequest};
pub use region::resolve_target_region;
pub(crate) use region::{
    even_physical_crop, fit_fixed_size_crop, logical_rect_to_region, output_render_target_spec,
};
pub(crate) use screencopy::screencopy_dmabuf_flags_supported;
pub(crate) use shm::{write_mapped_capture_to_shm, write_rgba_to_shm_argb8888};
use wgpu_readback::WgpuCaptureCtx;

/// Pre-resolved output and physical crop for starting an isolated single-window video recording.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ResolvedWindowRecording {
    pub(crate) window_id: WindowId,
    pub(crate) output_id: OutputId,
    pub(crate) logical_region: [i32; 4],
    pub(crate) physical_crop: kylver_gpu::CaptureCropRect,
}

/// Panel key of the interactive Rune capture overlay (excluded from captured pixels).
pub const CAPTURE_OVERLAY_PANEL_KEY: &str = "capture-overlay";
/// Panel key of the click-through recording border HUD (excluded from captured pixels).
pub const CAPTURE_HUD_PANEL_KEY: &str = "capture-hud";

/// Monotonic identifier for a `zwlr_screencopy_frame_v1` resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScreencopyFrameId(pub u64);

/// Immediate outcome returned by [`CaptureManager::handle_action`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureActionOutcome {
    /// Forward an overlay UI command to `kylver-shell`.
    OpenOverlay {
        /// Requested initial overlay mode.
        mode: CaptureOverlayMode,
    },
    /// Action queued or executed cleanly with a human-readable summary and optional lifecycle
    /// event to broadcast to `kylver-shell`.
    Ok {
        /// Short summary message (returned to `kylverctl`).
        message: String,
        /// Optional event emitted immediately (e.g. `RecordingStarted` or `RecordingStopped`).
        event: Option<CaptureEventPayload>,
    },
}

struct PendingScreenshot {
    region: [i32; 4],
    only_window: Option<WindowId>,
    include_cursor: bool,
    copy_to_clipboard: bool,
    save_path: PathBuf,
    annotate: bool,
}

struct ScreencopyFrameSpec {
    resource: ZwlrScreencopyFrameV1,
    target_output_id: OutputId,
    target_output_name: String,
    output_size: (u32, u32),
    output_transform: OutputTransform,
    region: [i32; 4],
    overlay_cursor: bool,
    pending_buffer: Option<WlBuffer>,
    with_damage: bool,
}

enum AsyncCaptureCompletion {
    ScreenshotSaved {
        path: String,
        hdr_path: Option<String>,
        width: u32,
        height: u32,
        png_bytes: Option<Vec<u8>>,
        annotate: bool,
    },
    RecordingFinished {
        path: String,
        duration_ms: u64,
        frames: u64,
        width: u32,
        height: u32,
        error: Option<String>,
    },
    Error {
        message: String,
    },
}

struct ActiveRecording {
    session_id: u64,
    target_output_id: OutputId,
    target: CaptureTarget,
    only_window: Option<WindowId>,
    region: [i32; 4],
    width: u32,
    height: u32,
    audio: CaptureAudioMode,
    fps: u32,
    include_cursor: bool,
    is_hdr10: bool,
    display_peak_nits: f32,
    display_min_nits: f32,
    max_fall_nits: f32,
    output_path: PathBuf,
    encoder: String,
    started_at: Instant,
    started_at_unix_ms: u64,
    next_frame_at: Instant,
    frame_interval: Duration,
    frames_written: Arc<AtomicU64>,
    alive: Arc<AtomicBool>,
    frame_tx: Option<mpsc::SyncSender<Vec<u8>>>,
    worker: Option<JoinHandle<()>>,
}

/// Compositor-owned screen/video capture engine and `zwlr_screencopy_manager_v1` coordinator.
pub struct CaptureManager {
    next_screencopy_id: u64,
    next_recording_session_id: u64,
    screencopy_frames: HashMap<ScreencopyFrameId, ScreencopyFrameSpec>,
    pending_screenshots: Vec<PendingScreenshot>,
    pending_live_captures: Vec<PendingLiveCapture>,
    active_recording: Option<ActiveRecording>,
    pending_async_recording_sessions: VecDeque<u64>,
    async_tx: mpsc::Sender<AsyncCaptureCompletion>,
    async_rx: mpsc::Receiver<AsyncCaptureCompletion>,
    detected_sdr_encoder: Option<String>,
    detected_hdr10_encoder: Option<Option<String>>,
    last_screenshot_path: Option<String>,
    last_recording_path: Option<String>,
    frozen_phase: FrozenCapturePhase,
    frozen_started_at: Option<Instant>,
    frozen_overlay_seen_visible: bool,
    frozen_release_requested: bool,
    recording_color_mode: kylver_tokens::hdr::RecordingColorMode,
    recording_output_is_hdr: bool,
    recording_target_output_id: Option<OutputId>,
    recording_mastering_nits: (f32, f32, f32),
}

impl Default for CaptureManager {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptureManager {
    /// Creates an idle capture manager with zero background threads or GPU allocations.
    #[must_use]
    pub fn new() -> Self {
        let (async_tx, async_rx) = mpsc::channel();
        Self {
            next_screencopy_id: 1,
            next_recording_session_id: 1,
            screencopy_frames: HashMap::new(),
            pending_screenshots: Vec::new(),
            pending_live_captures: Vec::new(),
            active_recording: None,
            pending_async_recording_sessions: VecDeque::new(),
            async_tx,
            async_rx,
            detected_sdr_encoder: None,
            detected_hdr10_encoder: None,
            last_screenshot_path: None,
            last_recording_path: None,
            frozen_phase: FrozenCapturePhase::Inactive,
            frozen_started_at: None,
            frozen_overlay_seen_visible: false,
            frozen_release_requested: false,
            recording_color_mode: kylver_tokens::hdr::RecordingColorMode::Sdr,
            recording_output_is_hdr: false,
            recording_target_output_id: None,
            recording_mastering_nits: (1000.0, 0.0, 400.0),
        }
    }

    pub(crate) fn queue_live_capture(&mut self, request: PendingLiveCapture) {
        self.pending_live_captures.push(request);
    }

    pub(crate) fn fail_pending_live_captures(
        &mut self,
        code: kylver_protocol::automation::ErrorCode,
        message: &str,
    ) {
        for req in std::mem::take(&mut self.pending_live_captures) {
            req.fail(code, message);
        }
    }

    /// Updates the HDR10 recording policy applied to subsequently started recordings.
    pub fn set_recording_hdr_policy(
        &mut self,
        mode: kylver_tokens::hdr::RecordingColorMode,
        output_is_hdr: bool,
    ) {
        self.recording_color_mode = mode;
        self.recording_output_is_hdr = output_is_hdr;
    }

    /// Updates the recording target output ID and mastering luminance metadata (`peak`, `min`,
    /// `max_fall` in cd/m²) used for subsequent HDR10 recordings.
    pub fn set_recording_target_context(
        &mut self,
        target_output_id: OutputId,
        mode: kylver_tokens::hdr::RecordingColorMode,
        output_is_hdr: bool,
        mastering_nits: (f32, f32, f32),
    ) {
        self.recording_target_output_id = Some(target_output_id);
        self.recording_color_mode = mode;
        self.recording_output_is_hdr = output_is_hdr;
        self.recording_mastering_nits = mastering_nits;
    }

    /// Executes or queues a [`CaptureAction`] from IPC, D-Bus, keybinds, or `kylver-shell`.
    ///
    /// # Errors
    /// Returns a human-readable error if the requested target is invalid, a recording is already
    /// running (for `RecordStart`), no recording is active (for `RecordStop`), or spawning
    /// `ffmpeg` fails.
    pub fn handle_action(
        &mut self,
        action: CaptureAction,
        output_size: CoreSize,
        windows: &[WindowSummary],
        wayland_display: &str,
        headless: bool,
    ) -> Result<CaptureActionOutcome, String> {
        self.handle_action_with_window_recording(
            action,
            output_size,
            windows,
            wayland_display,
            headless,
            None,
        )
    }

    pub(crate) fn handle_action_with_window_recording(
        &mut self,
        action: CaptureAction,
        output_size: CoreSize,
        windows: &[WindowSummary],
        _wayland_display: &str,
        headless: bool,
        window_recording: Option<ResolvedWindowRecording>,
    ) -> Result<CaptureActionOutcome, String> {
        let env = CaptureEnvironment {
            output_size,
            windows,
            headless,
        };
        self.dispatch_action(action, env, window_recording)
    }

    fn dispatch_action(
        &mut self,
        action: CaptureAction,
        env: CaptureEnvironment<'_>,
        window_recording: Option<ResolvedWindowRecording>,
    ) -> Result<CaptureActionOutcome, String> {
        let request = match action {
            CaptureAction::Overlay { mode } => {
                return Ok(CaptureActionOutcome::OpenOverlay {
                    mode: mode.unwrap_or_default(),
                });
            }
            CaptureAction::Status => return Ok(self.recording_status()),
            CaptureAction::Screenshot {
                target,
                include_cursor,
                copy_to_clipboard,
                save_path,
                annotate,
            } => {
                let (region, only_window) =
                    resolve_target_region(target, env.output_size, env.windows, false)?;

                let save_path = paths::screenshot_path(save_path)?;
                return Ok(self.queue_screenshot(PendingScreenshot {
                    region,
                    only_window,
                    include_cursor,
                    copy_to_clipboard,
                    save_path,
                    annotate,
                }));
            }
            CaptureAction::RecordStop => return self.stop_recording(),
            CaptureAction::RecordToggle { .. } if self.is_recording() => {
                return self.stop_recording();
            }
            CaptureAction::RecordStart {
                target,
                include_cursor,
                audio,
                fps,
                save_path,
            } => RecordingRequest {
                target,
                window_recording,
                include_cursor,
                audio,
                fps,
                save_path,
            },
            CaptureAction::RecordToggle {
                target,
                include_cursor,
                audio,
                fps,
            } => RecordingRequest {
                target,
                window_recording,
                include_cursor,
                audio,
                fps,
                save_path: None,
            },
        };
        self.start_recording(request, env)
    }

    fn recording_status(&self) -> CaptureActionOutcome {
        let status = if self.is_recording() {
            "recording"
        } else {
            "idle"
        };
        CaptureActionOutcome::Ok {
            message: status.to_owned(),
            event: None,
        }
    }
}

impl KylverState {
    /// Executes any due Stage B `wgpu` captures (screenshots, `zwlr_screencopy_v1`,
    /// `ext-image-copy-capture-v1`, and active screen recording frames) using [`StageBSceneHost`],
    /// [`kylver_gpu::DmabufCaptureBlitter`], and [`kylver_gpu::AsyncCaptureReadback`].
    ///
    /// - Reuses `rendered_output` directly (zero redundant full-scene re-render) whenever no
    ///   capture UI (`capture-overlay`, `capture-hud`) is visible, `rendered_output` matches the
    ///   target output and supports the required usages, the capture is not single-window
    ///   isolated, and cursor inclusion matches `include_software_cursor`.
    /// - Otherwise renders a capture-filtered frame (`exclude_capture_ui: true`) into a pooled
    ///   offscreen `Rgba8Unorm` capture texture on `scene`.
    /// - Fulfills client DMA-BUF `zwlr_screencopy_v1` / `ext-image-copy-capture-v1` buffers via
    ///   zero-copy [`kylver_gpu::DmabufCaptureBlitter`] (zero CPU readback), falls back cleanly to
    ///   [`kylver_gpu::AsyncCaptureReadback::read_region_sync`] for `wl_shm` and PNG screenshots,
    ///   and uses non-blocking async staging copies for active recordings so VSync never stalls.
    pub fn process_wgpu_captures(
        &mut self,
        scene: &mut StageBSceneHost,
        panel_host: &mut MemfdPanelHost,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        include_software_cursor: bool,
    ) {
        let rendered_output_id = rendered_output.map(|_| {
            self.primary_output()
                .map_or_else(|| self.core.focused_output(), |out| out.id)
        });
        self.process_wgpu_captures_for_output(
            scene,
            panel_host,
            rendered_output_id,
            rendered_output,
            include_software_cursor,
            true,
        );
    }

    /// Multi-output aware Stage B `wgpu` capture execution entrypoint.
    ///
    /// When `process_primary_work` is `true`, drains screenshots, active recording frames, and
    /// all ready `zwlr_screencopy_v1` / `ext-image-copy-capture-v1` frames (reusing
    /// `rendered_output` when `rendered_output_id` matches each frame's target output). When
    /// `process_primary_work` is `false` (for secondary DRM output slots), fulfills only ready
    /// frames targeting `rendered_output_id` so they reuse that output's rendered scanout texture
    /// with zero re-render.
    pub fn process_wgpu_captures_for_output(
        &mut self,
        scene: &mut StageBSceneHost,
        panel_host: &mut MemfdPanelHost,
        rendered_output_id: Option<OutputId>,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        include_software_cursor: bool,
        process_primary_work: bool,
    ) {
        self.process_wgpu_captures_inner(
            scene,
            panel_host,
            rendered_output_id,
            rendered_output,
            include_software_cursor,
            process_primary_work,
            false,
        );
    }

    pub fn process_wgpu_captures_nonblocking_for_output(
        &mut self,
        scene: &mut StageBSceneHost,
        panel_host: &mut MemfdPanelHost,
        rendered_output_id: Option<OutputId>,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        include_software_cursor: bool,
        process_primary_work: bool,
    ) {
        self.process_wgpu_captures_inner(
            scene,
            panel_host,
            rendered_output_id,
            rendered_output,
            include_software_cursor,
            process_primary_work,
            true,
        );
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "shared capture dispatch helper supporting both synchronous and non-blocking SHM fulfillment"
    )]
    fn process_wgpu_captures_inner(
        &mut self,
        scene: &mut StageBSceneHost,
        panel_host: &mut MemfdPanelHost,
        rendered_output_id: Option<OutputId>,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        include_software_cursor: bool,
        process_primary_work: bool,
        nonblocking_image_copy: bool,
    ) {
        // Only primary passes refresh the focused-output recording policy; secondary output slots
        // must never overwrite `recording_output_is_hdr` or `recording_target_output_id`.
        if process_primary_work {
            let focused_oid = self.core.focused_output();
            let focused_is_hdr = crate::backend::scene::output_id_is_hdr(self, focused_oid);
            let (cal, _, _, _) =
                crate::backend::scene::resolve_output_hdr_calibration(self, focused_oid);
            self.capture.set_recording_target_context(
                focused_oid,
                self.hdr_store.capture().recording_color_mode,
                focused_is_hdr,
                (
                    cal.effective_peak_nits,
                    cal.min_luminance_nits,
                    cal.max_frame_avg_luminance_nits,
                ),
            );
        }
        let has_in_flight_async =
            process_primary_work && scene.capture_readback.in_flight_count() > 0;
        let has_due = if process_primary_work {
            self.capture.has_work_due()
                || self.capture.should_release_frozen_textures(
                    self.shell.is_capture_overlay_visible(),
                    self.shell.is_connected(),
                    Instant::now(),
                )
        } else {
            rendered_output_id
                .is_some_and(|oid| self.capture.has_pending_screencopy_for_output(oid))
        };
        if has_due || has_in_flight_async {
            // Move `CaptureManager` out temporarily to avoid simultaneous `&mut self` and
            // `&mut self.capture` borrows while calling
            // `StageBSceneHost::render_output_frame_into_view`.
            let mut capture = std::mem::take(&mut self.capture);

            let needs_snapshot = WgpuCaptureCtx {
                state: self,
                scene,
                panel_host,
                rendered_output_id,
                rendered_output,
                include_software_cursor,
                process_primary_work,
            }
            .process(&mut capture);
            self.capture = capture;
            if needs_snapshot {
                self.push_shell_state_snapshot();
            }
        }

        if nonblocking_image_copy {
            self.process_image_copy_captures_nonblocking_for_output(
                scene,
                panel_host,
                rendered_output_id,
                rendered_output,
                include_software_cursor,
                process_primary_work,
            );
        } else {
            self.process_image_copy_captures_for_output(
                scene,
                panel_host,
                rendered_output_id,
                rendered_output,
                include_software_cursor,
                process_primary_work,
            );
        }
    }
}

// ============================================================================
// Standard `zwlr_screencopy_manager_v1` (v3) Wayland Global & Dispatch
// ============================================================================
impl GlobalDispatch<ZwlrScreencopyManagerV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrScreencopyManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        crate::security_context::can_view_privileged_desktop(&client)
    }
}

impl Dispatch<ZwlrScreencopyManagerV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwlrScreencopyManagerV1,
        request: zwlr_screencopy_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let (frame_new, overlay_cursor, output, requested_region) = match request {
            zwlr_screencopy_manager_v1::Request::CaptureOutput {
                frame,
                overlay_cursor,
                output,
            } => (frame, overlay_cursor != 0, output, None),
            zwlr_screencopy_manager_v1::Request::CaptureOutputRegion {
                frame,
                overlay_cursor,
                output,
                x,
                y,
                width,
                height,
            } => (
                frame,
                overlay_cursor != 0,
                output,
                Some([x, y, width, height]),
            ),
            zwlr_screencopy_manager_v1::Request::Destroy | _ => return,
        };

        let id = state.capture.allocate_screencopy_id();
        let frame_res = data_init.init(frame_new, id);

        screencopy::FrameRequest {
            output,
            overlay_cursor,
            requested_region,
        }
        .register(state, id, frame_res);
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, ScreencopyFrameId> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrScreencopyFrameV1,
        request: zwlr_screencopy_frame_v1::Request,
        id: &ScreencopyFrameId,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let copy = match request {
            zwlr_screencopy_frame_v1::Request::Copy { buffer } => (buffer, false),
            zwlr_screencopy_frame_v1::Request::CopyWithDamage { buffer } => (buffer, true),
            zwlr_screencopy_frame_v1::Request::Destroy => {
                state.capture.screencopy_frames.remove(id);
                return;
            }
            _ => return,
        };
        state.queue_screencopy(id, resource, copy);
    }

    fn destroyed(
        state: &mut Self,
        _client_id: smithay::reexports::wayland_server::backend::ClientId,
        _resource: &ZwlrScreencopyFrameV1,
        id: &ScreencopyFrameId,
    ) {
        state.capture.screencopy_frames.remove(id);
    }
}

#[cfg(test)]
mod tests;
