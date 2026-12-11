//! Native compositor screen/video capture engine and `zwlr_screencopy_manager_v1` protocol server.
//!
//! Provides two complementary capture paths sharing a single offscreen `GlesRenderer` readback
//! pipeline (plus a deterministic headless fallback for integration tests):
//! - **Native Kylver capture:** PNG screenshots (encoded on a worker thread with optional Wayland
//!   clipboard copy via `wl-copy`) and hardware-accelerated H.264 MP4 recordings (`ffmpeg` with
//!   `h264_nvenc` → `h264_vaapi` → `libx264` auto-detection and optional PipeWire/PulseAudio
//!   system/microphone audio).
//! - **Standard `zwlr_screencopy_manager_v1` (v3):** Lets external Wayland utilities (`grim`,
//!   color pickers, etc.) capture Kylver outputs and regions directly over Wayland `wl_shm`.

use std::{
    collections::{HashMap, VecDeque},
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use chrono::Local;
use image::{ImageBuffer, ImageFormat, Rgba};
use kylver_core::{Size as CoreSize, WindowId};
use kylver_gpu::{CaptureCropRect, MemfdPanelHost};
use kylver_protocol::ipc::{
    CaptureAction, CaptureAudioMode, CaptureEventPayload, CaptureOverlayMode,
    CaptureStatusSnapshot, CaptureTarget, WindowSummary,
};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            Bind, ExportMem, Frame, Offscreen, Renderer, TextureMapping,
            element::memory::MemoryRenderBuffer,
            gles::{GlesRenderer, GlesTexture},
            utils::draw_render_elements,
        },
    },
    reexports::{
        wayland_protocols_wlr::screencopy::v1::server::{
            zwlr_screencopy_frame_v1::{self, Flags as ScreencopyFlags, ZwlrScreencopyFrameV1},
            zwlr_screencopy_manager_v1::{self, ZwlrScreencopyManagerV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
            protocol::{wl_buffer::WlBuffer, wl_shm},
        },
    },
    utils::{Buffer as BufferCoord, Physical, Rectangle, Size as SmithaySize, Transform},
    wayland::shm::with_buffer_contents_mut,
};
use tracing::{debug, info, warn};

use crate::{
    backend::{
        render::{
            BG_COLOR, SceneCaptureOptions, SceneRenderState, build_scene_elements_with_options,
        },
        scene::{StageBRenderOptions, StageBSceneHost},
    },
    state::KylverState,
};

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
    wayland_display: String,
}

struct ScreencopyFrameSpec {
    resource: ZwlrScreencopyFrameV1,
    region: [i32; 4],
    overlay_cursor: bool,
    pending_buffer: Option<WlBuffer>,
    with_damage: bool,
}

enum AsyncCaptureCompletion {
    ScreenshotSaved {
        path: String,
        width: u32,
        height: u32,
        copied_to_clipboard: bool,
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
    target: CaptureTarget,
    only_window: Option<WindowId>,
    region: [i32; 4],
    width: u32,
    height: u32,
    audio: CaptureAudioMode,
    fps: u32,
    include_cursor: bool,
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
    active_recording: Option<ActiveRecording>,
    pending_async_recording_sessions: VecDeque<u64>,
    async_tx: mpsc::Sender<AsyncCaptureCompletion>,
    async_rx: mpsc::Receiver<AsyncCaptureCompletion>,
    detected_encoder: Option<String>,
    last_screenshot_path: Option<String>,
    last_recording_path: Option<String>,
    offscreen_tex: Option<(GlesTexture, SmithaySize<i32, BufferCoord>)>,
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
            active_recording: None,
            pending_async_recording_sessions: VecDeque::new(),
            async_tx,
            async_rx,
            detected_encoder: None,
            last_screenshot_path: None,
            last_recording_path: None,
            offscreen_tex: None,
        }
    }

    /// Returns `true` if a screen recording is currently active.
    #[must_use]
    pub fn is_recording(&self) -> bool {
        self.active_recording.is_some()
    }

    /// Returns `true` if any screenshot or `zwlr_screencopy` frame is queued for the next pass.
    #[must_use]
    pub fn has_pending_one_shot(&self) -> bool {
        !self.pending_screenshots.is_empty()
            || self
                .screencopy_frames
                .values()
                .any(|f| f.pending_buffer.is_some())
    }

    /// Returns `true` if the active screen recording is due to capture a frame right now.
    #[must_use]
    pub fn recording_frame_due(&self) -> bool {
        self.active_recording
            .as_ref()
            .is_some_and(|rec| Instant::now() >= rec.next_frame_at)
    }

    /// Returns `true` if any capture work (screenshot, screencopy, or due recording frame) should
    /// execute immediately.
    #[must_use]
    pub fn has_work_due(&self) -> bool {
        self.has_pending_one_shot() || self.recording_frame_due()
    }

    /// Returns the remaining duration until the next scheduled video recording frame, if recording
    /// is active. Used by the DRM/nested event loops to pace recording without spinning when idle.
    #[must_use]
    pub fn next_recording_wait(&self) -> Option<Duration> {
        let rec = self.active_recording.as_ref()?;
        Some(rec.next_frame_at.saturating_duration_since(Instant::now()))
    }

    /// Builds a serializable [`CaptureStatusSnapshot`] embedded inside
    /// [`kylver_protocol::ipc::CompositorSnapshot`].
    #[must_use]
    pub fn status_snapshot(&self) -> CaptureStatusSnapshot {
        if let Some(rec) = &self.active_recording {
            CaptureStatusSnapshot {
                recording: true,
                target: Some(rec.target),
                region: Some(rec.region),
                audio: rec.audio,
                fps: rec.fps,
                include_cursor: rec.include_cursor,
                output_path: Some(rec.output_path.to_string_lossy().into_owned()),
                encoder: Some(rec.encoder.clone()),
                started_at_unix_ms: Some(rec.started_at_unix_ms),
                elapsed_ms: u64::try_from(rec.started_at.elapsed().as_millis()).unwrap_or(u64::MAX),
                frames_written: rec.frames_written.load(Ordering::Relaxed),
                last_screenshot_path: self.last_screenshot_path.clone(),
                last_recording_path: self.last_recording_path.clone(),
            }
        } else {
            CaptureStatusSnapshot {
                recording: false,
                target: None,
                region: None,
                audio: CaptureAudioMode::None,
                fps: 0,
                include_cursor: false,
                output_path: None,
                encoder: None,
                started_at_unix_ms: None,
                elapsed_ms: 0,
                frames_written: 0,
                last_screenshot_path: self.last_screenshot_path.clone(),
                last_recording_path: self.last_recording_path.clone(),
            }
        }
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
        match action {
            CaptureAction::Overlay { mode } => Ok(CaptureActionOutcome::OpenOverlay {
                mode: mode.unwrap_or_default(),
            }),
            CaptureAction::Status => Ok(CaptureActionOutcome::Ok {
                message: if self.is_recording() {
                    "recording".to_owned()
                } else {
                    "idle".to_owned()
                },
                event: None,
            }),
            CaptureAction::Screenshot {
                target,
                include_cursor,
                copy_to_clipboard,
                save_path,
            } => {
                let (region, only_window) =
                    resolve_target_region(target, output_size, windows, false)?;
                let path = match save_path {
                    Some(raw) if !raw.trim().is_empty() => PathBuf::from(raw),
                    _ => default_screenshot_path(),
                };
                if let Some(parent) = path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    fs::create_dir_all(parent).map_err(|err| {
                        format!(
                            "failed to create screenshot directory {}: {err}",
                            parent.display()
                        )
                    })?;
                }
                let path_str = path.to_string_lossy().into_owned();
                self.pending_screenshots.push(PendingScreenshot {
                    region,
                    only_window,
                    include_cursor,
                    copy_to_clipboard,
                    save_path: path,
                    wayland_display: wayland_display.to_owned(),
                });
                info!(
                    path = %path_str,
                    ?region,
                    include_cursor,
                    copy_to_clipboard,
                    "queued native compositor screenshot"
                );
                Ok(CaptureActionOutcome::Ok {
                    message: format!("Screenshot queued: {path_str}"),
                    event: None,
                })
            }
            CaptureAction::RecordStart {
                target,
                include_cursor,
                audio,
                fps,
                save_path,
            } => self.start_recording(
                target,
                include_cursor,
                audio,
                fps,
                save_path,
                output_size,
                windows,
                headless,
            ),
            CaptureAction::RecordStop => self.stop_recording(),
            CaptureAction::RecordToggle {
                target,
                include_cursor,
                audio,
                fps,
            } => {
                if self.is_recording() {
                    self.stop_recording()
                } else {
                    self.start_recording(
                        target,
                        include_cursor,
                        audio,
                        fps,
                        None,
                        output_size,
                        windows,
                        headless,
                    )
                }
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "structured recording parameters forwarded directly from CaptureAction::RecordStart"
    )]
    fn start_recording(
        &mut self,
        target: CaptureTarget,
        include_cursor: bool,
        audio: CaptureAudioMode,
        fps: u32,
        save_path: Option<String>,
        output_size: CoreSize,
        windows: &[WindowSummary],
        headless: bool,
    ) -> Result<CaptureActionOutcome, String> {
        if self.active_recording.is_some() {
            return Err("a screen recording is already active".to_owned());
        }
        let (region, only_window) = resolve_target_region(target, output_size, windows, true)?;
        let fps = fps.clamp(10, 120);
        let path = match save_path {
            Some(raw) if !raw.trim().is_empty() => PathBuf::from(raw),
            _ => default_recording_path(),
        };
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|err| {
                format!(
                    "failed to create recordings directory {}: {err}",
                    parent.display()
                )
            })?;
        }

        let width = u32::try_from(region[2].max(2)).unwrap_or(2);
        let height = u32::try_from(region[3].max(2)).unwrap_or(2);
        let encoder = if headless {
            "headless-mock".to_owned()
        } else {
            self.detect_encoder()
        };

        let frames_written = Arc::new(AtomicU64::new(0));
        let alive = Arc::new(AtomicBool::new(true));
        let (frame_tx, frame_rx) = mpsc::sync_channel::<Vec<u8>>(2);
        let started_at = Instant::now();
        let started_at_unix_ms = now_unix_ms();

        let worker = if headless {
            let out_path = path.clone();
            let frames_counter = Arc::clone(&frames_written);
            let alive_flag = Arc::clone(&alive);
            let tx_done = self.async_tx.clone();
            Some(
                thread::Builder::new()
                    .name("kylver-rec-headless".to_owned())
                    .spawn(move || {
                        let mut count = 0_u64;
                        while let Ok(_frame) = frame_rx.recv() {
                            count += 1;
                            frames_counter.store(count, Ordering::Relaxed);
                        }
                        alive_flag.store(false, Ordering::Relaxed);
                        let _ = fs::write(
                            &out_path,
                            format!("kylver-headless-recording {width}x{height} frames={count}\n"),
                        );
                        let duration_ms =
                            u64::try_from(started_at.elapsed().as_millis()).unwrap_or(0);
                        let _ = tx_done.send(AsyncCaptureCompletion::RecordingFinished {
                            path: out_path.to_string_lossy().into_owned(),
                            duration_ms,
                            frames: count,
                            width,
                            height,
                            error: None,
                        });
                    })
                    .map_err(|err| format!("failed to spawn headless recorder thread: {err}"))?,
            )
        } else {
            let child = spawn_ffmpeg_recorder(&path, width, height, fps, audio, &encoder)?;
            let out_path = path.clone();
            let frames_counter = Arc::clone(&frames_written);
            let alive_flag = Arc::clone(&alive);
            let tx_done = self.async_tx.clone();
            Some(
                thread::Builder::new()
                    .name("kylver-ffmpeg-pipe".to_owned())
                    .spawn(move || {
                        run_ffmpeg_writer_thread(
                            child,
                            frame_rx,
                            out_path,
                            width,
                            height,
                            started_at,
                            frames_counter,
                            alive_flag,
                            tx_done,
                        );
                    })
                    .map_err(|err| format!("failed to spawn ffmpeg writer thread: {err}"))?,
            )
        };

        let path_str = path.to_string_lossy().into_owned();
        let frame_interval = Duration::from_secs_f64(1.0 / f64::from(fps));
        let session_id = self.next_recording_session_id;
        self.next_recording_session_id = self.next_recording_session_id.wrapping_add(1).max(1);
        self.active_recording = Some(ActiveRecording {
            session_id,
            target,
            only_window,
            region,
            width,
            height,
            audio,
            fps,
            include_cursor,
            output_path: path,
            encoder: encoder.clone(),
            started_at,
            started_at_unix_ms,
            next_frame_at: started_at,
            frame_interval,
            frames_written,
            alive,
            frame_tx: Some(frame_tx),
            worker,
        });

        info!(
            path = %path_str,
            ?region,
            fps,
            audio = audio.as_str(),
            encoder = %encoder,
            "started native compositor screen recording"
        );

        Ok(CaptureActionOutcome::Ok {
            message: format!(
                "Recording started ({encoder}, {width}x{height} @ {fps}fps): {path_str}"
            ),
            event: Some(CaptureEventPayload::RecordingStarted {
                path: path_str,
                region,
                fps,
                audio,
                encoder,
            }),
        })
    }

    fn stop_recording(&mut self) -> Result<CaptureActionOutcome, String> {
        let Some(mut rec) = self.active_recording.take() else {
            return Err("no screen recording is currently active".to_owned());
        };
        // Closing the channel closes `ffmpeg` stdin so it writes the MP4 trailer cleanly.
        drop(rec.frame_tx.take());
        let path_str = rec.output_path.to_string_lossy().into_owned();
        let duration_ms = u64::try_from(rec.started_at.elapsed().as_millis()).unwrap_or(0);
        let frames = rec.frames_written.load(Ordering::Relaxed);
        let width = u32::try_from(rec.region[2].max(2)).unwrap_or(2);
        let height = u32::try_from(rec.region[3].max(2)).unwrap_or(2);

        // Detach worker join onto a short background reaper if ffmpeg needs a moment to flush
        // moov atom, so the compositor event loop never stalls during stop.
        if let Some(worker) = rec.worker.take() {
            let _ = thread::Builder::new()
                .name("kylver-rec-reap".to_owned())
                .spawn(move || {
                    let _ = worker.join();
                });
        }

        self.last_recording_path = Some(path_str.clone());
        info!(
            path = %path_str,
            duration_ms,
            frames,
            "stopping native compositor screen recording"
        );
        Ok(CaptureActionOutcome::Ok {
            message: format!("Recording stopped: {path_str}"),
            event: Some(CaptureEventPayload::RecordingStopped {
                path: path_str,
                duration_ms,
                frames,
                width,
                height,
            }),
        })
    }

    /// Drains async completion messages from PNG encoder and `ffmpeg` writer threads.
    ///
    /// Returns any [`CaptureEventPayload`] events that should be sent to `kylver-shell`.
    pub fn poll_completions(&mut self) -> Vec<CaptureEventPayload> {
        let mut events = Vec::new();

        // Check if active recording process exited prematurely.
        if let Some(rec) = &self.active_recording
            && !rec.alive.load(Ordering::Relaxed)
            && let Some(mut dead) = self.active_recording.take()
        {
            drop(dead.frame_tx.take());
            if let Some(worker) = dead.worker.take() {
                let _ = worker.join();
            }
        }

        while let Ok(msg) = self.async_rx.try_recv() {
            match msg {
                AsyncCaptureCompletion::ScreenshotSaved {
                    path,
                    width,
                    height,
                    copied_to_clipboard,
                } => {
                    self.last_screenshot_path = Some(path.clone());
                    events.push(CaptureEventPayload::ScreenshotSaved {
                        path,
                        width,
                        height,
                        copied_to_clipboard,
                    });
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
                        events.push(CaptureEventPayload::Error { message: err });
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
                    }
                }
                AsyncCaptureCompletion::Error { message } => {
                    warn!(error = %message, "capture worker error");
                    events.push(CaptureEventPayload::Error { message });
                }
            }
        }
        events
    }

    /// Executes any due GPU captures (screenshots, `zwlr_screencopy` frames, and active recording
    /// frames) using an offscreen `GlesTexture` + `ExportMem` readback.
    ///
    /// Does **zero** GPU work when no capture is pending or due.
    pub fn process_gpu_captures(
        &mut self,
        renderer: &mut GlesRenderer,
        state: &KylverState,
        scene: &mut SceneRenderState,
        cursor_buffer: Option<&MemoryRenderBuffer>,
    ) {
        if !self.has_work_due() {
            return;
        }

        let out_size = state.core.output_size();
        let out_w = out_size.width.max(1);
        let out_h = out_size.height.max(1);

        // 1. Drain pending screenshots.
        let screenshots = std::mem::take(&mut self.pending_screenshots);
        for req in screenshots {
            let opts = SceneCaptureOptions {
                include_cursor: req.include_cursor,
                exclude_capture_ui: true,
                only_window: req.only_window,
            };
            match self.capture_region_gles(
                renderer,
                state,
                scene,
                cursor_buffer,
                (out_w, out_h),
                req.region,
                opts,
            ) {
                Ok((rgba, w, h)) => {
                    spawn_png_encoder_worker(
                        rgba,
                        w,
                        h,
                        req.save_path,
                        req.copy_to_clipboard,
                        req.wayland_display,
                        self.async_tx.clone(),
                    );
                }
                Err(err) => {
                    let _ = self.async_tx.send(AsyncCaptureCompletion::Error {
                        message: format!("screenshot capture failed: {err}"),
                    });
                }
            }
        }

        // 2. Fulfill pending `zwlr_screencopy_frame_v1` requests.
        let ready_ids: Vec<ScreencopyFrameId> = self
            .screencopy_frames
            .iter()
            .filter_map(|(&id, spec)| spec.pending_buffer.is_some().then_some(id))
            .collect();
        for id in ready_ids {
            let Some(mut spec) = self.screencopy_frames.remove(&id) else {
                continue;
            };
            let Some(buffer) = spec.pending_buffer.take() else {
                continue;
            };
            if !spec.resource.is_alive() {
                continue;
            }
            let opts = SceneCaptureOptions {
                include_cursor: spec.overlay_cursor,
                exclude_capture_ui: true,
                only_window: None,
            };
            match self.capture_region_gles(
                renderer,
                state,
                scene,
                cursor_buffer,
                (out_w, out_h),
                spec.region,
                opts,
            ) {
                Ok((rgba, w, h)) => {
                    fulfill_screencopy_frame(
                        &spec.resource,
                        &buffer,
                        &rgba,
                        w,
                        h,
                        spec.with_damage,
                    );
                }
                Err(err) => {
                    warn!(error = %err, "zwlr_screencopy GPU capture failed");
                    spec.resource.failed();
                }
            }
        }

        // 3. Capture a recording frame if due.
        let rec_params = self.active_recording.as_ref().and_then(|rec| {
            let now = Instant::now();
            if now >= rec.next_frame_at {
                Some((
                    rec.region,
                    rec.include_cursor,
                    rec.only_window,
                    rec.frame_interval,
                ))
            } else {
                None
            }
        });

        if let Some((region, include_cursor, only_window, interval)) = rec_params {
            let opts = SceneCaptureOptions {
                include_cursor,
                exclude_capture_ui: true,
                only_window,
            };
            match self.capture_region_gles(
                renderer,
                state,
                scene,
                cursor_buffer,
                (out_w, out_h),
                region,
                opts,
            ) {
                Ok((rgba, _w, _h)) => {
                    if let Some(rec) = self.active_recording.as_mut() {
                        let now = Instant::now();
                        rec.next_frame_at = (rec.next_frame_at + interval).max(now);
                        if let Some(tx) = &rec.frame_tx {
                            match tx.try_send(rgba) {
                                Ok(()) | Err(mpsc::TrySendError::Full(_)) => {}
                                Err(mpsc::TrySendError::Disconnected(_)) => {
                                    rec.alive.store(false, Ordering::Relaxed);
                                }
                            }
                        }
                    }
                }
                Err(err) => {
                    warn!(error = %err, "video recording GPU capture frame failed");
                    if let Some(rec) = self.active_recording.as_mut() {
                        rec.next_frame_at = Instant::now() + interval;
                    }
                }
            }
        }
    }

    /// Executes pending screenshots, `zwlr_screencopy` frames, and recording ticks deterministically
    /// in `--backend headless` (without a GLES context).
    pub fn process_headless_captures(&mut self) {
        if !self.has_work_due() {
            return;
        }

        let screenshots = std::mem::take(&mut self.pending_screenshots);
        for req in screenshots {
            let w = u32::try_from(req.region[2].max(1)).unwrap_or(1);
            let h = u32::try_from(req.region[3].max(1)).unwrap_or(1);
            let rgba = synthetic_rgba_frame(w, h);
            spawn_png_encoder_worker(
                rgba,
                w,
                h,
                req.save_path,
                false, // never invoke host wl-copy during headless runs
                req.wayland_display,
                self.async_tx.clone(),
            );
        }

        let ready_ids: Vec<ScreencopyFrameId> = self
            .screencopy_frames
            .iter()
            .filter_map(|(&id, spec)| spec.pending_buffer.is_some().then_some(id))
            .collect();
        for id in ready_ids {
            let Some(mut spec) = self.screencopy_frames.remove(&id) else {
                continue;
            };
            let Some(buffer) = spec.pending_buffer.take() else {
                continue;
            };
            if !spec.resource.is_alive() {
                continue;
            }
            let w = u32::try_from(spec.region[2].max(1)).unwrap_or(1);
            let h = u32::try_from(spec.region[3].max(1)).unwrap_or(1);
            let rgba = synthetic_rgba_frame(w, h);
            fulfill_screencopy_frame(&spec.resource, &buffer, &rgba, w, h, spec.with_damage);
        }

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

    #[expect(
        clippy::too_many_arguments,
        reason = "offscreen GLES capture threads renderer, state, scene, cursor, bounds, and filter"
    )]
    fn capture_region_gles(
        &mut self,
        renderer: &mut GlesRenderer,
        state: &KylverState,
        scene: &mut SceneRenderState,
        cursor_buffer: Option<&MemoryRenderBuffer>,
        output_dims: (i32, i32),
        region: [i32; 4],
        options: SceneCaptureOptions,
    ) -> anyhow::Result<(Vec<u8>, u32, u32)> {
        let out_size_buf: SmithaySize<i32, BufferCoord> = (output_dims.0, output_dims.1).into();
        let out_size_phys: SmithaySize<i32, Physical> = (output_dims.0, output_dims.1).into();

        // Reuse a single offscreen GLES RGBA8 texture across capture frames when output size matches.
        let need_alloc = self
            .offscreen_tex
            .as_ref()
            .is_none_or(|(_, sz)| *sz != out_size_buf);
        if need_alloc {
            let tex: GlesTexture = renderer
                .create_buffer(Fourcc::Abgr8888, out_size_buf)
                .map_err(|err| anyhow::anyhow!("failed to allocate capture GlesTexture: {err}"))?;
            self.offscreen_tex = Some((tex, out_size_buf));
        }

        let (tex, _) = self
            .offscreen_tex
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("capture offscreen texture missing"))?;

        // Build scene elements before binding the offscreen FBO (surface imports may switch GL state).
        let mut elements = build_scene_elements_with_options(
            renderer,
            state,
            scene,
            if options.include_cursor {
                cursor_buffer
            } else {
                None
            },
            options,
        )?;
        elements.reverse();

        let full_damage = Rectangle::from_size(out_size_phys);
        let mut fb = renderer
            .bind(tex)
            .map_err(|err| anyhow::anyhow!("failed to bind offscreen capture texture: {err}"))?;
        {
            // `Transform::Normal` matches DRM/GBM FBO orientation: screen `(0, 0)` lands at
            // texture row `0`, so `glReadPixels(rx, ry, rw, rh)` reads upright top-down RGBA
            // pixels directly for both full-screen and cropped region/window captures.
            let mut frame = renderer
                .render(&mut fb, out_size_phys, Transform::Normal)
                .map_err(|err| anyhow::anyhow!("failed to begin offscreen capture frame: {err}"))?;
            frame
                .clear(BG_COLOR, &[full_damage])
                .map_err(|err| anyhow::anyhow!("failed to clear offscreen capture frame: {err}"))?;
            draw_render_elements::<GlesRenderer, _, _>(&mut frame, 1.0, &elements, &[full_damage])
                .map_err(|err| {
                    anyhow::anyhow!("failed to draw offscreen capture elements: {err}")
                })?;
            let _ = frame.finish().map_err(|err| {
                anyhow::anyhow!("failed to finish offscreen capture frame: {err}")
            })?;
        }

        let rx = region[0].clamp(0, output_dims.0.saturating_sub(1));
        let ry = region[1].clamp(0, output_dims.1.saturating_sub(1));
        let rw = region[2].clamp(1, output_dims.0 - rx);
        let rh = region[3].clamp(1, output_dims.1 - ry);
        let read_rect = Rectangle::<i32, BufferCoord>::new((rx, ry).into(), (rw, rh).into());

        let mapping = renderer
            .copy_framebuffer(&fb, read_rect, Fourcc::Abgr8888)
            .map_err(|err| {
                anyhow::anyhow!("failed to copy offscreen capture framebuffer: {err}")
            })?;
        drop(fb);
        let pixels = renderer
            .map_texture(&mapping)
            .map_err(|err| anyhow::anyhow!("failed to map offscreen capture pixels: {err}"))?;

        let w = u32::try_from(rw).unwrap_or(1);
        let h = u32::try_from(rh).unwrap_or(1);
        let expected_len = (w as usize) * (h as usize) * 4;
        let mut rgba = vec![0_u8; expected_len];
        let copy_len = expected_len.min(pixels.len());
        rgba[..copy_len].copy_from_slice(&pixels[..copy_len]);
        // Ensure captured pixels are opaque alpha so PNG/video never looks transparent over dark apps.
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        let _ = mapping.flipped();
        Ok((rgba, w, h))
    }

    fn detect_encoder(&mut self) -> String {
        if let Some(ref enc) = self.detected_encoder {
            return enc.clone();
        }
        let chosen = probe_ffmpeg_encoder();
        info!(encoder = %chosen, "selected ffmpeg hardware/software H.264 encoder");
        self.detected_encoder = Some(chosen.clone());
        chosen
    }

    fn allocate_screencopy_id(&mut self) -> ScreencopyFrameId {
        let id = ScreencopyFrameId(self.next_screencopy_id);
        self.next_screencopy_id = self.next_screencopy_id.saturating_add(1);
        id
    }
}

impl Drop for CaptureManager {
    fn drop(&mut self) {
        if let Some(mut rec) = self.active_recording.take() {
            drop(rec.frame_tx.take());
            if let Some(worker) = rec.worker.take() {
                let _ = worker.join();
            }
        }
    }
}

impl KylverState {
    /// Executes any due Stage B `wgpu` captures (screenshots, `zwlr_screencopy_v1`, and active
    /// screen recording frames) using [`StageBSceneHost`] and [`kylver_gpu::AsyncCaptureReadback`].
    ///
    /// - Reuses `rendered_output` directly (zero redundant full-scene re-render) whenever no
    ///   capture UI (`capture-overlay`, `capture-hud`) is visible, `rendered_output` supports
    ///   [`wgpu::TextureUsages::COPY_SRC`], the capture is not single-window isolated, and cursor
    ///   inclusion matches `include_software_cursor`.
    /// - Otherwise renders a capture-filtered frame (`exclude_capture_ui: true`) into a pooled
    ///   offscreen `Rgba8Unorm` capture texture on `scene` before reading back.
    /// - Uses synchronous [`kylver_gpu::AsyncCaptureReadback::read_region_sync`] for instant
    ///   screenshots and `zwlr_screencopy_v1`, and non-blocking async staging copies
    ///   (`encode_copy` / `begin_map` / `try_poll_ready`) for active recordings so VSync never
    ///   stalls.
    pub fn process_wgpu_captures(
        &mut self,
        scene: &mut StageBSceneHost,
        panel_host: &mut MemfdPanelHost,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        include_software_cursor: bool,
    ) {
        let has_in_flight_async = scene.capture_readback.in_flight_count() > 0;
        if !self.capture.has_work_due() && !has_in_flight_async {
            return;
        }

        // Move `CaptureManager` out temporarily to avoid simultaneous `&mut self` and
        // `&mut self.capture` borrows while calling `StageBSceneHost::render_frame_into_view`.
        let mut capture = std::mem::take(&mut self.capture);
        capture.process_wgpu_captures_inner(
            self,
            scene,
            panel_host,
            rendered_output,
            include_software_cursor,
        );
        self.capture = capture;
    }
}

impl CaptureManager {
    fn process_wgpu_captures_inner(
        &mut self,
        state: &mut KylverState,
        scene: &mut StageBSceneHost,
        panel_host: &mut MemfdPanelHost,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        include_software_cursor: bool,
    ) {
        // 0. Always drain any previously submitted non-blocking async recording readbacks first.
        self.drain_async_wgpu_recording_frames(panel_host, scene);

        if !self.has_work_due() {
            return;
        }

        let out_size = state.core.output_size();
        let out_w = u32::try_from(out_size.width.max(1)).unwrap_or(1);
        let out_h = u32::try_from(out_size.height.max(1)).unwrap_or(1);
        let output_dims = (out_w, out_h);

        // 1. Drain pending instant screenshots synchronously via `read_region_sync`.
        let screenshots = std::mem::take(&mut self.pending_screenshots);
        for req in screenshots {
            let crop = clamp_region_to_crop(req.region, out_w, out_h);
            let opts = StageBRenderOptions {
                include_cursor: req.include_cursor,
                exclude_capture_ui: true,
                only_window: req.only_window,
            };
            match scene.capture_region_sync_for_state(
                state,
                panel_host,
                rendered_output,
                output_dims,
                crop,
                opts,
                include_software_cursor,
            ) {
                Ok(result) => {
                    spawn_png_encoder_worker(
                        result.rgba,
                        result.width,
                        result.height,
                        req.save_path,
                        req.copy_to_clipboard,
                        req.wayland_display,
                        self.async_tx.clone(),
                    );
                }
                Err(err) => {
                    let _ = self.async_tx.send(AsyncCaptureCompletion::Error {
                        message: format!("wgpu screenshot capture failed: {err}"),
                    });
                }
            }
        }

        // 2. Fulfill pending `zwlr_screencopy_frame_v1` requests synchronously.
        let ready_ids: Vec<ScreencopyFrameId> = self
            .screencopy_frames
            .iter()
            .filter_map(|(&id, spec)| spec.pending_buffer.is_some().then_some(id))
            .collect();
        for id in ready_ids {
            let Some(mut spec) = self.screencopy_frames.remove(&id) else {
                continue;
            };
            let Some(buffer) = spec.pending_buffer.take() else {
                continue;
            };
            if !spec.resource.is_alive() {
                continue;
            }
            let crop = clamp_region_to_crop(spec.region, out_w, out_h);
            let opts = StageBRenderOptions {
                include_cursor: spec.overlay_cursor,
                exclude_capture_ui: true,
                only_window: None,
            };
            match scene.capture_region_sync_for_state(
                state,
                panel_host,
                rendered_output,
                output_dims,
                crop,
                opts,
                include_software_cursor,
            ) {
                Ok(result) => {
                    fulfill_screencopy_frame(
                        &spec.resource,
                        &buffer,
                        &result.rgba,
                        result.width,
                        result.height,
                        spec.with_damage,
                    );
                }
                Err(err) => {
                    warn!(error = %err, "zwlr_screencopy wgpu capture failed");
                    spec.resource.failed();
                }
            }
        }

        // 3. Queue a non-blocking async staging copy for the active recording if a frame is due.
        let rec_params = self.active_recording.as_ref().and_then(|rec| {
            let now = Instant::now();
            if now >= rec.next_frame_at {
                Some((
                    rec.session_id,
                    rec.region,
                    rec.width,
                    rec.height,
                    rec.include_cursor,
                    rec.only_window,
                    rec.frame_interval,
                ))
            } else {
                None
            }
        });

        if let Some((session_id, region, rec_w, rec_h, include_cursor, only_window, interval)) =
            rec_params
        {
            let crop = clamp_region_to_crop(region, out_w, out_h);
            // Skip queueing a frame if output resized smaller than the active ffmpeg pipe dims.
            if crop.width != rec_w || crop.height != rec_h {
                debug!(
                    expected_w = rec_w,
                    expected_h = rec_h,
                    crop_w = crop.width,
                    crop_h = crop.height,
                    "skipping async wgpu recording frame due to output/recording dimension mismatch"
                );
                if let Some(rec) = self.active_recording.as_mut() {
                    rec.next_frame_at = Instant::now() + interval;
                }
                return;
            }
            let opts = StageBRenderOptions {
                include_cursor,
                exclude_capture_ui: true,
                only_window,
            };
            match scene.start_capture_region_async_for_state(
                state,
                panel_host,
                rendered_output,
                output_dims,
                crop,
                opts,
                include_software_cursor,
            ) {
                Ok(Some(_ticket)) => {
                    self.pending_async_recording_sessions.push_back(session_id);
                    if let Some(rec) = self.active_recording.as_mut() {
                        let now = Instant::now();
                        rec.next_frame_at = (rec.next_frame_at + interval).max(now);
                    }
                    // Opportunistically drain if the copy already finished (e.g. fast GPU/llvmpipe).
                    self.drain_async_wgpu_recording_frames(panel_host, scene);
                }
                Ok(None) => {
                    // All async staging slots are busy: apply backpressure without stalling VSync.
                }
                Err(err) => {
                    warn!(error = %err, "video recording wgpu capture frame failed");
                    if let Some(rec) = self.active_recording.as_mut() {
                        rec.next_frame_at = Instant::now() + interval;
                    }
                }
            }
        }
    }

    fn drain_async_wgpu_recording_frames(
        &mut self,
        panel_host: &MemfdPanelHost,
        scene: &mut StageBSceneHost,
    ) {
        if scene.capture_readback.in_flight_count() == 0 {
            self.pending_async_recording_sessions.clear();
            return;
        }
        let ctx = panel_host.context();
        loop {
            match scene.capture_readback.try_poll_ready(ctx) {
                Ok(Some(result)) => {
                    let frame_session = self.pending_async_recording_sessions.pop_front();
                    if let Some(rec) = self.active_recording.as_mut() {
                        let expected_bytes = (rec.width as usize)
                            .saturating_mul(rec.height as usize)
                            .saturating_mul(4);
                        let session_matches = frame_session == Some(rec.session_id);
                        let dims_match = result.width == rec.width
                            && result.height == rec.height
                            && result.rgba.len() == expected_bytes;
                        if !session_matches || !dims_match {
                            debug!(
                                ?frame_session,
                                active_session = rec.session_id,
                                frame_w = result.width,
                                frame_h = result.height,
                                expected_w = rec.width,
                                expected_h = rec.height,
                                "dropping stale or dimension-mismatched async wgpu recording frame"
                            );
                            continue;
                        }
                        if let Some(tx) = &rec.frame_tx {
                            match tx.try_send(result.rgba) {
                                Ok(()) | Err(mpsc::TrySendError::Full(_)) => {}
                                Err(mpsc::TrySendError::Disconnected(_)) => {
                                    rec.alive.store(false, Ordering::Relaxed);
                                }
                            }
                        }
                    }
                }
                Ok(None) => break,
                Err(err) => {
                    let _ = self.pending_async_recording_sessions.pop_front();
                    warn!(error = %err, "non-blocking wgpu recording capture poll failed");
                    break;
                }
            }
        }
        if scene.capture_readback.in_flight_count() == 0 {
            self.pending_async_recording_sessions.clear();
        }
    }
}

fn clamp_region_to_crop(region: [i32; 4], out_w: u32, out_h: u32) -> CaptureCropRect {
    let max_x = i32::try_from(out_w.saturating_sub(1)).unwrap_or(i32::MAX);
    let max_y = i32::try_from(out_h.saturating_sub(1)).unwrap_or(i32::MAX);
    let out_w_i32 = i32::try_from(out_w).unwrap_or(i32::MAX);
    let out_h_i32 = i32::try_from(out_h).unwrap_or(i32::MAX);

    let rx = region[0].clamp(0, max_x);
    let ry = region[1].clamp(0, max_y);
    let rw = region[2].clamp(1, (out_w_i32 - rx).max(1));
    let rh = region[3].clamp(1, (out_h_i32 - ry).max(1));

    CaptureCropRect::new(
        u32::try_from(rx).unwrap_or(0),
        u32::try_from(ry).unwrap_or(0),
        u32::try_from(rw).unwrap_or(1),
        u32::try_from(rh).unwrap_or(1),
    )
}

/// Resolves a [`CaptureTarget`] into clamped output-local `[x, y, width, height]` bounds and an
/// optional single-window isolation [`WindowId`].
///
/// When `even_dimensions` is `true` (required for H.264 YUV420P video encoding), width and height
/// are rounded down to the nearest even integer `>= 2`.
///
/// # Errors
/// Returns an error if a target window does not exist or has empty geometry, or if the clamped
/// region is empty.
pub fn resolve_target_region(
    target: CaptureTarget,
    output_size: CoreSize,
    windows: &[WindowSummary],
    even_dimensions: bool,
) -> Result<([i32; 4], Option<WindowId>), String> {
    let out_w = output_size.width.max(2);
    let out_h = output_size.height.max(2);

    let (raw_rect, only_window) = match target {
        CaptureTarget::FullScreen => ([0, 0, out_w, out_h], None),
        CaptureTarget::Region {
            x,
            y,
            width,
            height,
        } => {
            if width == 0 || height == 0 {
                return Err("capture region width and height must be positive".to_owned());
            }
            (
                [
                    x,
                    y,
                    i32::try_from(width).unwrap_or(out_w),
                    i32::try_from(height).unwrap_or(out_h),
                ],
                None,
            )
        }
        CaptureTarget::Window { id } => {
            let win = windows
                .iter()
                .find(|w| w.id == id)
                .ok_or_else(|| format!("window {id} not found for capture"))?;
            if win.geometry[2] <= 0 || win.geometry[3] <= 0 {
                return Err(format!("window {id} has no visible geometry to capture"));
            }
            (win.geometry, Some(WindowId(id)))
        }
    };

    let x0 = raw_rect[0].clamp(0, out_w - 1);
    let y0 = raw_rect[1].clamp(0, out_h - 1);
    let x1 = raw_rect[0].saturating_add(raw_rect[2]).clamp(x0 + 1, out_w);
    let y1 = raw_rect[1].saturating_add(raw_rect[3]).clamp(y0 + 1, out_h);

    let mut w = (x1 - x0).max(1);
    let mut h = (y1 - y0).max(1);
    if even_dimensions {
        w = (w & !1).max(2);
        h = (h & !1).max(2);
        let x = x0.min(out_w - w);
        let y = y0.min(out_h - h);
        return Ok(([x.max(0), y.max(0), w, h], only_window));
    }
    Ok(([x0, y0, w, h], only_window))
}

fn default_screenshot_path() -> PathBuf {
    let base = resolve_xdg_user_dir("XDG_PICTURES_DIR", "Pictures").join("Screenshots");
    let stamp = Local::now().format("%Y-%m-%d-%H%M%S");
    base.join(format!("kylver-{stamp}.png"))
}

fn default_recording_path() -> PathBuf {
    let base = resolve_xdg_user_dir("XDG_VIDEOS_DIR", "Videos").join("Recordings");
    let stamp = Local::now().format("%Y-%m-%d-%H%M%S");
    base.join(format!("kylver-{stamp}.mp4"))
}

fn resolve_xdg_user_dir(env_key: &str, home_subdir: &str) -> PathBuf {
    if let Some(val) = std::env::var_os(env_key).filter(|v| !v.is_empty()) {
        return PathBuf::from(val);
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home).join(home_subdir);
    }
    PathBuf::from("/tmp/kylver-captures")
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn synthetic_rgba_frame(width: u32, height: u32) -> Vec<u8> {
    let mut rgba = vec![0_u8; (width as usize) * (height as usize) * 4];
    let r = (BG_COLOR.r() * 255.0).round() as u8;
    let g = (BG_COLOR.g() * 255.0).round() as u8;
    let b = (BG_COLOR.b() * 255.0).round() as u8;
    for px in rgba.as_chunks_mut::<4>().0 {
        px[0] = r;
        px[1] = g;
        px[2] = b;
        px[3] = 255;
    }
    rgba
}

fn spawn_png_encoder_worker(
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    save_path: PathBuf,
    copy_to_clipboard: bool,
    wayland_display: String,
    tx: mpsc::Sender<AsyncCaptureCompletion>,
) {
    let _ = thread::Builder::new()
        .name("kylver-png-encode".to_owned())
        .spawn(move || {
            let Some(img) = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(width, height, rgba) else {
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
            let copied = if copy_to_clipboard {
                copy_png_to_wayland_clipboard(&png_bytes, &wayland_display)
            } else {
                false
            };
            let _ = tx.send(AsyncCaptureCompletion::ScreenshotSaved {
                path: save_path.to_string_lossy().into_owned(),
                width,
                height,
                copied_to_clipboard: copied,
            });
        });
}

fn copy_png_to_wayland_clipboard(png_bytes: &[u8], wayland_display: &str) -> bool {
    if wayland_display.is_empty() {
        return false;
    }
    let mut cmd = Command::new("wl-copy");
    cmd.args(["--type", "image/png"])
        .env("WAYLAND_DISPLAY", wayland_display)
        .env_remove("WAYLAND_SOCKET")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut child) = cmd.spawn() else {
        debug!("wl-copy not available; skipping PNG clipboard copy");
        return false;
    };
    if let Some(mut stdin) = child.stdin.take()
        && stdin.write_all(png_bytes).is_err()
    {
        return false;
    }
    // `wl-copy` forks a background daemon immediately after EOF on stdin, so waiting briefly
    // reaps the parent process cleanly without blocking.
    let _ = child.wait();
    true
}

fn probe_ffmpeg_encoder() -> String {
    let output = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .env_remove("WAYLAND_SOCKET")
        .output();
    let Ok(out) = output else {
        return "libx264".to_owned();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    // Prefer NVIDIA NVENC when a GPU device node exists, then VAAPI, then libx264.
    if text.contains("h264_nvenc") && Path::new("/dev/nvidia0").exists() {
        return "h264_nvenc".to_owned();
    }
    if text.contains("h264_vaapi") && Path::new("/dev/dri/renderD128").exists() {
        return "h264_vaapi".to_owned();
    }
    "libx264".to_owned()
}

fn resolve_default_pulse_monitor() -> Option<String> {
    let out = Command::new("pactl")
        .args(["get-default-sink"])
        .env_remove("WAYLAND_SOCKET")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let sink = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if sink.is_empty() {
        None
    } else {
        Some(format!("{sink}.monitor"))
    }
}

fn spawn_ffmpeg_recorder(
    output_path: &Path,
    width: u32,
    height: u32,
    fps: u32,
    audio: CaptureAudioMode,
    encoder: &str,
) -> Result<Child, String> {
    let mut cmd = Command::new("ffmpeg");
    cmd.env_remove("WAYLAND_SOCKET")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    cmd.args([
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "rawvideo",
        "-pixel_format",
        "rgba",
        "-video_size",
        &format!("{width}x{height}"),
        "-framerate",
        &fps.to_string(),
        "-i",
        "pipe:0",
    ]);

    match audio {
        CaptureAudioMode::None => {}
        CaptureAudioMode::System => {
            if let Some(monitor) = resolve_default_pulse_monitor() {
                cmd.args(["-f", "pulse", "-i", &monitor]);
            } else {
                warn!(
                    "failed to resolve default Pulse/PipeWire sink monitor; recording video only"
                );
            }
        }
        CaptureAudioMode::Mic => {
            cmd.args(["-f", "pulse", "-i", "default"]);
        }
        CaptureAudioMode::Both => {
            if let Some(monitor) = resolve_default_pulse_monitor() {
                cmd.args([
                    "-f",
                    "pulse",
                    "-i",
                    &monitor,
                    "-f",
                    "pulse",
                    "-i",
                    "default",
                    "-filter_complex",
                    "[1:a][2:a]amix=inputs=2:duration=longest:dropout_transition=0[aout]",
                    "-map",
                    "0:v",
                    "-map",
                    "[aout]",
                ]);
            } else {
                cmd.args(["-f", "pulse", "-i", "default"]);
            }
        }
    }

    match encoder {
        "h264_nvenc" => {
            cmd.args([
                "-c:v",
                "h264_nvenc",
                "-preset",
                "p4",
                "-tune",
                "hq",
                "-rc",
                "vbr",
                "-cq",
                "20",
                "-pix_fmt",
                "yuv420p",
            ]);
        }
        "h264_vaapi" => {
            cmd.args([
                "-vaapi_device",
                "/dev/dri/renderD128",
                "-vf",
                "format=nv12,hwupload",
                "-c:v",
                "h264_vaapi",
                "-qp",
                "22",
            ]);
        }
        _ => {
            cmd.args([
                "-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p",
            ]);
        }
    }

    if audio != CaptureAudioMode::None {
        cmd.args(["-c:a", "aac", "-b:a", "192k"]);
    }

    cmd.args(["-movflags", "+faststart"]);
    cmd.arg(output_path);

    cmd.spawn()
        .map_err(|err| format!("failed to spawn ffmpeg ({encoder}): {err}"))
}

#[expect(
    clippy::too_many_arguments,
    reason = "background ffmpeg frame-piping thread state"
)]
fn run_ffmpeg_writer_thread(
    mut child: Child,
    frame_rx: mpsc::Receiver<Vec<u8>>,
    output_path: PathBuf,
    width: u32,
    height: u32,
    started_at: Instant,
    frames_written: Arc<AtomicU64>,
    alive: Arc<AtomicBool>,
    tx_done: mpsc::Sender<AsyncCaptureCompletion>,
) {
    let mut stdin = child.stdin.take();
    let mut count = 0_u64;
    let mut write_err: Option<String> = None;

    while let Ok(frame) = frame_rx.recv() {
        if let Some(ref mut pipe) = stdin {
            if let Err(err) = pipe.write_all(&frame) {
                write_err = Some(format!("ffmpeg pipe write failed: {err}"));
                break;
            }
            count += 1;
            frames_written.store(count, Ordering::Relaxed);
        } else {
            break;
        }
    }

    // Close stdin so ffmpeg flushes and finalizes the MP4 container cleanly.
    drop(stdin);
    let output = child.wait_with_output();
    alive.store(false, Ordering::Relaxed);

    let duration_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(0);
    let final_error = match output {
        Ok(out) if out.status.success() => write_err,
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            Some(if stderr.is_empty() {
                format!("ffmpeg exited with status {}", out.status)
            } else {
                format!("ffmpeg failed: {stderr}")
            })
        }
        Err(err) => Some(format!("failed to wait on ffmpeg: {err}")),
    };

    let _ = tx_done.send(AsyncCaptureCompletion::RecordingFinished {
        path: output_path.to_string_lossy().into_owned(),
        duration_ms,
        frames: count,
        width,
        height,
        error: final_error,
    });
}

fn fulfill_screencopy_frame(
    resource: &ZwlrScreencopyFrameV1,
    buffer: &WlBuffer,
    rgba: &[u8],
    width: u32,
    height: u32,
    with_damage: bool,
) {
    match write_rgba_to_shm_argb8888(buffer, rgba, width, height) {
        Ok(()) => {
            resource.flags(ScreencopyFlags::empty());
            if with_damage && resource.version() >= 2 {
                resource.damage(0, 0, width, height);
            }
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            let secs = now.as_secs();
            let tv_sec_hi = (secs >> 32) as u32;
            let tv_sec_lo = (secs & 0xffff_ffff) as u32;
            let tv_nsec = now.subsec_nanos();
            resource.ready(tv_sec_hi, tv_sec_lo, tv_nsec);
        }
        Err(err) => {
            warn!(error = %err, "failed to copy captured pixels into zwlr_screencopy wl_shm buffer");
            resource.failed();
        }
    }
}

/// Copies top-down RGBA8 bytes into a client `wl_shm` buffer formatted as `wl_shm::Format::Argb8888`
/// (little-endian `[B, G, R, A]`) without creating an aliased `&mut [u8]` slice into client-shared
/// memory.
#[expect(
    unsafe_code,
    reason = "Smithay's wl_shm::with_buffer_contents_mut provides a raw *mut u8 pointer into client shared memory; raw copy_nonoverlapping avoids UB from aliasing &mut slices"
)]
fn write_rgba_to_shm_argb8888(
    buffer: &WlBuffer,
    rgba: &[u8],
    width: u32,
    height: u32,
) -> Result<(), String> {
    let expected_w = i32::try_from(width).map_err(|_| "capture width overflow".to_owned())?;
    let expected_h = i32::try_from(height).map_err(|_| "capture height overflow".to_owned())?;

    let mut row_bgra = vec![0_u8; (width as usize) * 4];
    with_buffer_contents_mut(buffer, |ptr, pool_len, data| {
        if data.width != expected_w || data.height != expected_h {
            return Err(format!(
                "buffer size {}x{} does not match capture {}x{}",
                data.width, data.height, expected_w, expected_h
            ));
        }
        let offset = usize::try_from(data.offset).map_err(|_| "negative shm offset".to_owned())?;
        let stride = usize::try_from(data.stride).map_err(|_| "negative shm stride".to_owned())?;
        let row_bytes = (width as usize) * 4;
        if stride < row_bytes {
            return Err("shm buffer stride smaller than row bytes".to_owned());
        }
        let required = offset
            .checked_add(
                stride
                    .checked_mul(height as usize)
                    .ok_or("shm size overflow")?,
            )
            .ok_or("shm end overflow")?;
        if required > pool_len {
            return Err("shm pool smaller than declared buffer geometry".to_owned());
        }

        let is_abgr = matches!(
            data.format,
            wl_shm::Format::Abgr8888 | wl_shm::Format::Xbgr8888
        );
        for y in 0..(height as usize) {
            let src_row = &rgba[y * row_bytes..(y + 1) * row_bytes];
            let dst_offset = offset + y * stride;
            let dst_ptr = ptr.wrapping_add(dst_offset);
            if is_abgr {
                // SAFETY: `dst_offset + row_bytes <= required <= pool_len`, and `src_row` is a
                // disjoint Rust Vec. Writing through raw pointer avoids creating `&mut [u8]` over
                // client-mapped shared memory.
                unsafe {
                    std::ptr::copy_nonoverlapping(src_row.as_ptr(), dst_ptr, row_bytes);
                }
            } else {
                for (src_px, dst_px) in src_row
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(row_bgra.as_chunks_mut::<4>().0.iter_mut())
                {
                    dst_px[0] = src_px[2]; // B
                    dst_px[1] = src_px[1]; // G
                    dst_px[2] = src_px[0]; // R
                    dst_px[3] = src_px[3]; // A
                }
                // SAFETY: `dst_offset + row_bytes <= required <= pool_len`, and `row_bgra` is a
                // disjoint local scratch buffer.
                unsafe {
                    std::ptr::copy_nonoverlapping(row_bgra.as_ptr(), dst_ptr, row_bytes);
                }
            }
        }
        Ok(())
    })
    .map_err(|err| format!("wl_shm access error: {err:?}"))?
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
        let out_size = state.core.output_size();
        let out_w = out_size.width.max(1);
        let out_h = out_size.height.max(1);

        let (frame_new, overlay_cursor, region) = match request {
            zwlr_screencopy_manager_v1::Request::CaptureOutput {
                frame,
                overlay_cursor,
                output: _,
            } => (frame, overlay_cursor != 0, [0, 0, out_w, out_h]),
            zwlr_screencopy_manager_v1::Request::CaptureOutputRegion {
                frame,
                overlay_cursor,
                output: _,
                x,
                y,
                width,
                height,
            } => {
                let x0 = x.clamp(0, out_w - 1);
                let y0 = y.clamp(0, out_h - 1);
                let x1 = x.saturating_add(width).clamp(x0 + 1, out_w);
                let y1 = y.saturating_add(height).clamp(y0 + 1, out_h);
                (frame, overlay_cursor != 0, [x0, y0, x1 - x0, y1 - y0])
            }
            zwlr_screencopy_manager_v1::Request::Destroy | _ => return,
        };

        let id = state.capture.allocate_screencopy_id();
        let frame_res = data_init.init(frame_new, id);
        let width = u32::try_from(region[2].max(1)).unwrap_or(1);
        let height = u32::try_from(region[3].max(1)).unwrap_or(1);
        let stride = width.saturating_mul(4);

        frame_res.buffer(wl_shm::Format::Argb8888, width, height, stride);
        if frame_res.version() >= 3 {
            frame_res.buffer_done();
        }

        state.capture.screencopy_frames.insert(
            id,
            ScreencopyFrameSpec {
                resource: frame_res,
                region,
                overlay_cursor,
                pending_buffer: None,
                with_damage: false,
            },
        );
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
        match request {
            zwlr_screencopy_frame_v1::Request::Copy { buffer } => {
                if let Some(spec) = state.capture.screencopy_frames.get_mut(id) {
                    spec.pending_buffer = Some(buffer);
                    spec.with_damage = false;
                    state.needs_redraw = true;
                } else {
                    resource.failed();
                }
            }
            zwlr_screencopy_frame_v1::Request::CopyWithDamage { buffer } => {
                if let Some(spec) = state.capture.screencopy_frames.get_mut(id) {
                    spec.pending_buffer = Some(buffer);
                    spec.with_damage = true;
                    state.needs_redraw = true;
                } else {
                    resource.failed();
                }
            }
            zwlr_screencopy_frame_v1::Request::Destroy => {
                state.capture.screencopy_frames.remove(id);
            }
            _ => {}
        }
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
mod tests {
    use super::*;

    #[test]
    fn resolve_target_region_clamps_and_enforces_even_dimensions_for_video() {
        let out = CoreSize::new(1920, 1080);
        let (rect, win) = resolve_target_region(
            CaptureTarget::Region {
                x: 100,
                y: 50,
                width: 301,
                height: 205,
            },
            out,
            &[],
            true,
        )
        .expect("region should resolve");
        assert_eq!(rect, [100, 50, 300, 204]);
        assert!(win.is_none());
    }

    #[test]
    fn resolve_target_region_uses_window_geometry() {
        let out = CoreSize::new(1920, 1080);
        let windows = vec![WindowSummary {
            id: 42,
            app_id: "foot".to_owned(),
            title: "Terminal".to_owned(),
            workspace_id: 1,
            focused: true,
            floating: false,
            fullscreen: false,
            geometry: [12, 48, 940, 1020],
        }];
        let (rect, win) =
            resolve_target_region(CaptureTarget::Window { id: 42 }, out, &windows, false)
                .expect("window should resolve");
        assert_eq!(rect, [12, 48, 940, 1020]);
        assert_eq!(win, Some(WindowId(42)));
    }

    #[test]
    fn headless_screenshot_writes_valid_png_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let out_path = dir.path().join("shot.png");
        let mut mgr = CaptureManager::new();
        let outcome = mgr
            .handle_action(
                CaptureAction::Screenshot {
                    target: CaptureTarget::Region {
                        x: 10,
                        y: 10,
                        width: 64,
                        height: 48,
                    },
                    include_cursor: false,
                    copy_to_clipboard: false,
                    save_path: Some(out_path.to_string_lossy().into_owned()),
                },
                CoreSize::new(1280, 720),
                &[],
                "wayland-test",
                true,
            )
            .expect("queue screenshot");
        assert!(matches!(outcome, CaptureActionOutcome::Ok { .. }));
        mgr.process_headless_captures();

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut got_event = None;
        while Instant::now() < deadline {
            let events = mgr.poll_completions();
            if let Some(ev) = events.into_iter().next() {
                got_event = Some(ev);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        match got_event {
            Some(CaptureEventPayload::ScreenshotSaved {
                path,
                width,
                height,
                copied_to_clipboard,
            }) => {
                assert_eq!(PathBuf::from(&path), out_path);
                assert_eq!((width, height), (64, 48));
                assert!(!copied_to_clipboard);
                let img = image::open(&out_path).expect("saved PNG should decode cleanly");
                assert_eq!(img.width(), 64);
                assert_eq!(img.height(), 48);
            }
            other => panic!("expected ScreenshotSaved event, got {other:?}"),
        }
    }
}
