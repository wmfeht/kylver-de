// SPDX-License-Identifier: MIT

use crate::{backend::scene::StageBSceneHost, state::KylverState};
use kylver_core::{OutputId, Size as CoreSize, WindowId};
use kylver_gpu::wgpu;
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
    sync::mpsc,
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
#[cfg(test)]
pub(crate) use recording::RecordingMemFdProbe;
pub use recording::client::RecordingGpuContext;
pub(crate) use recording::client::RetiredRecordingPin;
use recording::client::{ProbeState, RecorderClient, RecordingRingState};
use recording::{CaptureEnvironment, RecordingRequest};
pub use region::resolve_target_region;
pub(crate) use region::{
    even_physical_crop, fit_fixed_size_crop, logical_rect_to_region, output_render_target_spec,
};
pub(crate) use screencopy::screencopy_dmabuf_flags_supported;
pub(crate) use shm::{write_mapped_capture_to_shm, write_rgba_to_shm_argb8888};
use wgpu_readback::WgpuCaptureCtx;

#[derive(Debug, Clone, Copy)]
pub(crate) struct ResolvedWindowRecording {
    pub(crate) window_id: WindowId,
    pub(crate) output_id: OutputId,
    pub(crate) logical_region: [i32; 4],
    pub(crate) physical_crop: kylver_gpu::CaptureCropRect,
}

pub const CAPTURE_OVERLAY_PANEL_KEY: &str = "capture-overlay";
pub const CAPTURE_HUD_PANEL_KEY: &str = "capture-hud";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScreencopyFrameId(pub u64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureActionOutcome {
    OpenOverlay {
        mode: CaptureOverlayMode,
    },
    Ok {
        message: String,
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
    RecordingStopped {
        path: String,
        duration_ms: u64,
        frames: u64,
        width: u32,
        height: u32,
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
    frames_written: u64,
    awaiting_ready: bool,
    pending_attach_format: Option<kylver_protocol::recorder::RecordingRingFormat>,
    ring: RecordingRingState,
    client: Option<RecorderClient>,
}

pub struct CaptureManager {
    next_screencopy_id: u64,
    next_recording_session_id: u64,
    screencopy_frames: HashMap<ScreencopyFrameId, ScreencopyFrameSpec>,
    pending_screenshots: Vec<PendingScreenshot>,
    pending_live_captures: Vec<PendingLiveCapture>,
    active_recording: Option<ActiveRecording>,
    pending_async_recording_sessions: VecDeque<(u64, u32)>,
    pending_retired_pins: Vec<RetiredRecordingPin>,
    pending_evicted_buffer_ids: Vec<kylver_gpu::ClientBufferId>,
    async_tx: mpsc::Sender<AsyncCaptureCompletion>,
    async_rx: mpsc::Receiver<AsyncCaptureCompletion>,
    probe_state: ProbeState,
    probe_generation: u64,
    probe_rx: Option<
        mpsc::Receiver<(
            u64,
            Result<kylver_protocol::recorder::RecorderProbeResult, String>,
        )>,
    >,
    hw_sdr_failed: bool,
    hw_hdr10_failed: bool,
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
    recording_gpu: RecordingGpuContext,
}

impl Default for CaptureManager {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptureManager {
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
            pending_retired_pins: Vec::new(),
            pending_evicted_buffer_ids: Vec::new(),
            async_tx,
            async_rx,
            probe_state: ProbeState::Pending,
            probe_generation: 1,
            probe_rx: None,
            hw_sdr_failed: false,
            hw_hdr10_failed: false,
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
            recording_gpu: RecordingGpuContext::default(),
        }
    }

    pub fn set_recording_gpu_context(&mut self, gpu: RecordingGpuContext) {
        if self.recording_gpu != gpu {
            self.probe_generation = self.probe_generation.saturating_add(1).max(1);
            self.probe_state = ProbeState::Pending;
            self.probe_rx = None;
            self.hw_sdr_failed = false;
            self.hw_hdr10_failed = false;
            self.recording_gpu = gpu;
        }
    }

    #[must_use]
    pub const fn recording_gpu_context(&self) -> &RecordingGpuContext {
        &self.recording_gpu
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

    pub fn set_recording_hdr_policy(
        &mut self,
        mode: kylver_tokens::hdr::RecordingColorMode,
        output_is_hdr: bool,
    ) {
        self.recording_color_mode = mode;
        self.recording_output_is_hdr = output_is_hdr;
    }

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
            None,
        );
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "extends non-blocking capture dispatch with explicit sync pool, source surface, and slot pin context"
    )]
    pub fn process_wgpu_captures_nonblocking_for_output(
        &mut self,
        scene: &mut StageBSceneHost,
        panel_host: &mut MemfdPanelHost,
        rendered_output_id: Option<OutputId>,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        include_software_cursor: bool,
        process_primary_work: bool,
        async_ctx: crate::image_capture::AsyncCaptureContext<'_>,
    ) {
        self.process_wgpu_captures_inner(
            scene,
            panel_host,
            rendered_output_id,
            rendered_output,
            include_software_cursor,
            process_primary_work,
            Some(async_ctx),
        );
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "shared capture dispatch helper supporting both synchronous and non-blocking async capture fulfillment"
    )]
    fn process_wgpu_captures_inner(
        &mut self,
        scene: &mut StageBSceneHost,
        panel_host: &mut MemfdPanelHost,
        rendered_output_id: Option<OutputId>,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        include_software_cursor: bool,
        process_primary_work: bool,
        async_ctx: Option<crate::image_capture::AsyncCaptureContext<'_>>,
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
        let has_evictions = !self.capture.pending_evicted_buffer_ids.is_empty();
        let has_due = if process_primary_work {
            self.capture.has_work_due()
                || self.capture.has_pending_recording_attach()
                || has_evictions
                || self.capture.should_release_frozen_textures(
                    self.shell.is_capture_overlay_visible(),
                    self.shell.is_connected(),
                    Instant::now(),
                )
        } else {
            rendered_output_id.is_some_and(|oid| {
                self.capture.has_pending_screencopy_for_output(oid)
                    || self.capture.has_recording_due_for_output(oid)
            })
        };
        let mut remaining_async_ctx = async_ctx;
        if has_due || has_in_flight_async {
            // Move `CaptureManager` out temporarily to avoid simultaneous `&mut self` and
            // `&mut self.capture` borrows while calling scene render helpers.
            let mut capture = std::mem::take(&mut self.capture);
            let needs_snapshot = if let Some(ref mut ctx) = remaining_async_ctx {
                let reborrowed = ctx.source_surface.as_ref().map(reborrow_capture_source);
                let hdr_pin = ctx.source_pin.as_ref().and_then(|p| p.hdr_slot().cloned());
                WgpuCaptureCtx {
                    state: self,
                    scene,
                    panel_host,
                    rendered_output_id,
                    rendered_output,
                    include_software_cursor,
                    process_primary_work,
                    explicit_sync: ctx.explicit_sync.as_deref_mut(),
                    source_surface: reborrowed,
                    hdr_pin,
                }
                .process(&mut capture)
            } else {
                WgpuCaptureCtx {
                    state: self,
                    scene,
                    panel_host,
                    rendered_output_id,
                    rendered_output,
                    include_software_cursor,
                    process_primary_work,
                    explicit_sync: None,
                    source_surface: None,
                    hdr_pin: None,
                }
                .process(&mut capture)
            };
            self.capture = capture;
            if needs_snapshot {
                self.push_shell_state_snapshot();
            }
        }

        if let Some(async_ctx) = remaining_async_ctx {
            self.process_image_copy_captures_async_for_output(
                scene,
                panel_host,
                rendered_output_id,
                rendered_output,
                include_software_cursor,
                process_primary_work,
                async_ctx,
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

    pub(crate) fn process_recording_tap_for_output(
        &mut self,
        scene: &mut StageBSceneHost,
        panel_host: &mut MemfdPanelHost,
        output_id: OutputId,
        source_surface: Option<kylver_gpu::CaptureSourceSurface<'_>>,
        explicit_sync: &mut kylver_gpu::ExplicitSyncPool,
    ) -> Option<std::os::fd::OwnedFd> {
        if !self.capture.has_recording_due_for_output(output_id)
            && !self.capture.has_pending_recording_attach()
        {
            return None;
        }
        let mut capture = std::mem::take(&mut self.capture);
        let (release_fd, needs_snapshot) = WgpuCaptureCtx {
            state: self,
            scene,
            panel_host,
            rendered_output_id: Some(output_id),
            rendered_output: None,
            include_software_cursor: false,
            process_primary_work: true,
            explicit_sync: Some(explicit_sync),
            source_surface,
            hdr_pin: None,
        }
        .record_tap_for_output(&mut capture, output_id);
        self.capture = capture;
        if needs_snapshot {
            self.push_shell_state_snapshot();
        }
        release_fd
    }
}

fn reborrow_capture_source<'a>(
    src: &'a kylver_gpu::CaptureSourceSurface<'a>,
) -> kylver_gpu::CaptureSourceSurface<'a> {
    let mut out = kylver_gpu::CaptureSourceSurface {
        wgpu_texture: src.wgpu_texture,
        external_dmabuf: src
            .external_dmabuf
            .as_ref()
            .map(|ext| kylver_gpu::CaptureSourceDmabuf {
                cache_key: ext.cache_key,
                desc: ext.desc,
                ready_sync_fd: None,
                source_transform: ext.source_transform,
                transfer: ext.transfer,
            }),
        src_swap_rb: src.src_swap_rb,
    };
    if out.wgpu_texture.is_none() && out.external_dmabuf.is_none() {
        out.src_swap_rb = false;
    }
    out
}

// Standard `zwlr_screencopy_manager_v1` (v3) Wayland Global & Dispatch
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
