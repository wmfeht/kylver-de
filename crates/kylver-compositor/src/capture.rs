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

use std::{
    collections::{HashMap, VecDeque},
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Child, Stdio},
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
use kylver_core::{OutputId, Rect as CoreRect, Size as CoreSize, WindowId};
use kylver_gpu::{
    CaptureCropRect, DRM_FORMAT_ARGB8888, DRM_FORMAT_XRGB8888, DmabufPlaneDesc, MAX_DMABUF_PLANES,
    MemfdPanelHost, OutputTransform, ScanoutDmabufDesc, logical_rect_to_physical_transformed,
};
use kylver_protocol::ipc::{
    CaptureAction, CaptureAudioMode, CaptureEventPayload, CaptureOverlayMode,
    CaptureStatusSnapshot, CaptureTarget, WindowSummary,
};
use smithay::{
    backend::allocator::Buffer as AllocatorBuffer,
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
    utils::{Clock, Monotonic},
    wayland::{dmabuf::get_dmabuf, shm::with_buffer_contents_mut},
};
use tracing::{debug, info, warn};

use crate::{
    backend::scene::{OutputRenderTargetSpec, StageBRenderOptions, StageBSceneHost},
    output_registry::{ManagedOutput, OutputRegistry},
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
        width: u32,
        height: u32,
        png_bytes: Option<Vec<u8>>,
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

/// Maximum time a frozen screenshot backdrop may remain armed while waiting for `kylver-shell`
/// to acknowledge `capture_command("overlay")` with `set_visible(true)`. Guards against ever
/// leaving the desktop stuck frozen if `kylver-shell` drops the command or stalls.
const FROZEN_OVERLAY_ACK_TIMEOUT: Duration = Duration::from_secs(3);

/// Lifecycle state of compositor-owned frozen-frame screenshot capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FrozenCapturePhase {
    /// Live compositing; no frozen screenshot snapshot is pending or active.
    #[default]
    Inactive,
    /// Waiting for the Stage B GPU capture pass to snapshot all enabled outputs BEFORE
    /// `capture-overlay` steals keyboard/pointer focus (so client popovers, menus, tooltips, and
    /// overview remain intact in the frozen frame).
    PendingFreeze {
        /// Whether the compositor should emit `capture_command("overlay", {"mode":"screenshot"})`
        /// to `kylver-shell` as soon as the frozen snapshot finishes rendering.
        open_overlay_after_freeze: bool,
    },
    /// Frozen output snapshot(s) are held in [`StageBSceneHost`] and composited beneath
    /// `capture-overlay`; screenshots crop directly from the frozen texture(s).
    Frozen,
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
    frozen_phase: FrozenCapturePhase,
    frozen_started_at: Option<Instant>,
    frozen_overlay_seen_visible: bool,
    frozen_release_requested: bool,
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
            frozen_phase: FrozenCapturePhase::Inactive,
            frozen_started_at: None,
            frozen_overlay_seen_visible: false,
            frozen_release_requested: false,
        }
    }

    /// Returns the current frozen-frame screenshot lifecycle phase.
    #[must_use]
    pub const fn frozen_phase(&self) -> FrozenCapturePhase {
        self.frozen_phase
    }

    /// Returns `true` when frozen screenshot textures are actively displayed beneath the capture
    /// overlay.
    #[must_use]
    pub const fn is_frozen(&self) -> bool {
        matches!(self.frozen_phase, FrozenCapturePhase::Frozen)
    }

    /// Returns `true` when a frozen-frame snapshot is queued to run on the next GPU capture pass.
    #[must_use]
    pub const fn has_pending_freeze(&self) -> bool {
        matches!(self.frozen_phase, FrozenCapturePhase::PendingFreeze { .. })
    }

    /// Queues a frozen-frame snapshot that will open `capture-overlay` in screenshot mode as soon
    /// as the GPU snapshot completes (before stealing seat focus from any open client popover).
    pub fn request_frozen_overlay(&mut self) {
        self.frozen_phase = FrozenCapturePhase::PendingFreeze {
            open_overlay_after_freeze: true,
        };
        self.frozen_started_at = None;
        self.frozen_overlay_seen_visible = false;
        self.frozen_release_requested = false;
    }

    /// Queues a frozen-frame snapshot for an already-visible `capture-overlay` (e.g. opened via
    /// the status bar button or switched from Video back to Screenshot mode).
    pub fn request_freeze_for_visible_overlay(&mut self) {
        if matches!(self.frozen_phase, FrozenCapturePhase::Inactive) {
            self.frozen_phase = FrozenCapturePhase::PendingFreeze {
                open_overlay_after_freeze: false,
            };
            self.frozen_started_at = None;
            self.frozen_overlay_seen_visible = true;
            self.frozen_release_requested = false;
        }
    }

    /// Transitions `PendingFreeze` -> `Frozen` after GPU snapshot capture succeeds, returning
    /// whether the caller should now emit `capture_command("overlay", {"mode":"screenshot"})`.
    pub fn mark_frozen(&mut self, overlay_currently_visible: bool, now: Instant) -> bool {
        let open_overlay = match self.frozen_phase {
            FrozenCapturePhase::PendingFreeze {
                open_overlay_after_freeze,
            } => open_overlay_after_freeze,
            FrozenCapturePhase::Inactive | FrozenCapturePhase::Frozen => false,
        };
        self.frozen_phase = FrozenCapturePhase::Frozen;
        self.frozen_started_at = Some(now);
        self.frozen_overlay_seen_visible = overlay_currently_visible;
        self.frozen_release_requested = false;
        open_overlay
    }

    /// Records that `capture-overlay` became visible while frozen (arming clean release on hide).
    pub fn on_capture_overlay_shown(&mut self) {
        if self.is_frozen() {
            self.frozen_overlay_seen_visible = true;
            self.frozen_release_requested = false;
        }
    }

    /// Marks the frozen backdrop for release once any queued screenshot in the same dispatch
    /// batch finishes reading from it. If a freeze was still pending (never captured yet), cancels
    /// it immediately.
    pub fn request_unfreeze(&mut self) {
        match self.frozen_phase {
            FrozenCapturePhase::Inactive => {
                self.frozen_release_requested = false;
            }
            FrozenCapturePhase::PendingFreeze { .. } => {
                self.clear_freeze_immediately();
            }
            FrozenCapturePhase::Frozen => {
                self.frozen_release_requested = true;
            }
        }
    }

    /// Immediately resets all frozen-frame tracking back to [`FrozenCapturePhase::Inactive`].
    pub fn clear_freeze_immediately(&mut self) {
        self.frozen_phase = FrozenCapturePhase::Inactive;
        self.frozen_started_at = None;
        self.frozen_overlay_seen_visible = false;
        self.frozen_release_requested = false;
    }

    /// Returns `true` when frozen GPU textures should be released right now (never while a
    /// screenshot queued against the frozen frame is still pending).
    #[must_use]
    pub fn should_release_frozen_textures(
        &self,
        overlay_visible: bool,
        shell_connected: bool,
        now: Instant,
    ) -> bool {
        if !self.is_frozen() {
            return false;
        }
        if !self.pending_screenshots.is_empty() {
            return false;
        }
        if self.frozen_release_requested || !shell_connected {
            return true;
        }
        if self.frozen_overlay_seen_visible && !overlay_visible {
            return true;
        }
        if !self.frozen_overlay_seen_visible
            && !overlay_visible
            && self.frozen_started_at.is_some_and(|started| {
                now.saturating_duration_since(started) >= FROZEN_OVERLAY_ACK_TIMEOUT
            })
        {
            return true;
        }
        false
    }

    /// Returns `true` if a screen recording is currently active.
    #[must_use]
    pub fn is_recording(&self) -> bool {
        self.active_recording.is_some()
    }

    /// Returns `true` if an active screen recording explicitly targets `window_id`.
    #[must_use]
    pub fn is_recording_window(&self, window_id: WindowId) -> bool {
        self.active_recording.as_ref().is_some_and(|rec| {
            rec.only_window == Some(window_id)
                || matches!(rec.target, CaptureTarget::Window { id } if id == window_id.0)
        })
    }

    /// Returns the isolated [`WindowId`] targeted by an active single-window screen recording,
    /// if any.
    #[must_use]
    pub fn active_recording_window(&self) -> Option<WindowId> {
        self.active_recording
            .as_ref()
            .and_then(|rec| rec.only_window)
    }

    /// Returns `true` if any screenshot, `zwlr_screencopy` frame, or frozen-frame transition is
    /// queued for the next pass.
    #[must_use]
    pub fn has_pending_one_shot(&self) -> bool {
        !self.pending_screenshots.is_empty()
            || self.has_pending_freeze()
            || self.frozen_release_requested
            || self
                .screencopy_frames
                .values()
                .any(|f| f.pending_buffer.is_some())
    }

    /// Returns `true` if any ready `zwlr_screencopy_frame_v1` targets `output_id`.
    #[must_use]
    pub fn has_pending_screencopy_for_output(&self, output_id: OutputId) -> bool {
        self.screencopy_frames
            .values()
            .any(|f| f.target_output_id == output_id && f.pending_buffer.is_some())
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
        _wayland_display: &str,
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

    /// Immediately aborts all capture activity when the session locks: fails every pending
    /// `zwlr_screencopy_frame_v1`, drops queued screenshots and frozen screenshot frames, and
    /// stops any active screen recording so locked credentials can never be captured or recorded.
    pub fn abort_all_for_session_lock(&mut self) -> Option<CaptureEventPayload> {
        self.clear_freeze_immediately();
        self.pending_screenshots.clear();
        self.pending_async_recording_sessions.clear();
        let frames: Vec<ScreencopyFrameSpec> = self
            .screencopy_frames
            .drain()
            .map(|(_, spec)| spec)
            .collect();
        for spec in frames {
            if spec.resource.is_alive() {
                spec.resource.failed();
            }
        }
        if self.is_recording() {
            match self.stop_recording() {
                Ok(CaptureActionOutcome::Ok { event, .. }) => return event,
                Ok(CaptureActionOutcome::OpenOverlay { .. }) | Err(_) => {}
            }
        }
        None
    }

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
        for msg in self.drain_raw_completions() {
            match msg {
                AsyncCaptureCompletion::ScreenshotSaved {
                    path,
                    width,
                    height,
                    png_bytes,
                } => {
                    let copied_to_clipboard = png_bytes.is_some_and(&mut publish_clipboard);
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

    fn drain_raw_completions(&mut self) -> Vec<AsyncCaptureCompletion> {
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

        let mut drained = Vec::new();
        while let Ok(msg) = self.async_rx.try_recv() {
            drained.push(msg);
        }
        drained
    }

    /// Executes pending screenshots, `zwlr_screencopy` frames, and recording ticks deterministically
    /// in `--backend headless` (without a Vulkan/GPU context).
    pub fn process_headless_captures(&mut self) {
        self.process_headless_captures_with_outputs(None);
    }

    fn process_headless_captures_with_outputs(&mut self, outputs: Option<&OutputRegistry>) {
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
                req.copy_to_clipboard,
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
            if let Some(registry) = outputs
                && registry.get(spec.target_output_id).is_none_or(|out| {
                    !out.is_independent()
                        || (out.info.width.max(1), out.info.height.max(1)) != spec.output_size
                        || OutputTransform::from_quarter_turns(out.info.transform)
                            != spec.output_transform
                })
            {
                debug!(
                    output = %spec.target_output_name,
                    "failing headless zwlr_screencopy frame: target output is no longer active or changed geometry/transform"
                );
                spec.resource.failed();
                continue;
            }
            if get_dmabuf(&buffer).is_ok() {
                warn!(
                    output = %spec.target_output_name,
                    "rejecting DMA-BUF zwlr_screencopy buffer in headless mode without GPU context"
                );
                spec.resource.failed();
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
    /// Drains async capture completions on the compositor thread, publishing screenshot PNG bytes
    /// natively via [`Self::publish_compositor_clipboard`] before returning [`CaptureEventPayload`]
    /// notifications for `kylver-shell`.
    pub fn drain_capture_completions(&mut self) -> Vec<CaptureEventPayload> {
        let raw = self.capture.drain_raw_completions();
        let mut events = Vec::with_capacity(raw.len());
        for msg in raw {
            match msg {
                AsyncCaptureCompletion::ScreenshotSaved {
                    path,
                    width,
                    height,
                    png_bytes,
                } => {
                    let copied_to_clipboard = png_bytes.is_some_and(|bytes| {
                        self.publish_compositor_clipboard(vec![("image/png".to_owned(), bytes)])
                    });
                    self.capture.last_screenshot_path = Some(path.clone());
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
                        self.capture.last_recording_path = Some(path.clone());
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

    /// Executes pending headless screenshots, `zwlr_screencopy` frames (validating active
    /// `wl_output` liveness), `ext-image-copy-capture-v1` frames, and recording ticks in
    /// `--backend headless`.
    pub fn process_headless_captures(&mut self) {
        if self.core.is_locked() {
            if let Some(ev) = self.capture.abort_all_for_session_lock() {
                self.shell.send_capture_event(&ev);
            }
            self.image_capture.abort_all_for_session_lock();
            self.sync_x11_hidden_states();
            return;
        }
        let prev_rec = self.capture.active_recording_window();
        let mut capture = std::mem::take(&mut self.capture);
        capture.process_headless_captures_with_outputs(Some(&self.outputs));
        self.capture = capture;
        self.process_headless_image_copy_captures();
        if self.capture.active_recording_window() != prev_rec {
            self.sync_x11_hidden_states();
        }
    }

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
            capture.process_wgpu_captures_inner(
                self,
                scene,
                panel_host,
                rendered_output_id,
                rendered_output,
                include_software_cursor,
                process_primary_work,
            );
            self.capture = capture;
        }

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

impl CaptureManager {
    #[expect(
        clippy::too_many_arguments,
        reason = "internal capture dispatcher threads state, scene host, panel host, optional rendered output id/texture, cursor flag, and primary-work flag"
    )]
    fn process_wgpu_captures_inner(
        &mut self,
        state: &mut KylverState,
        scene: &mut StageBSceneHost,
        panel_host: &mut MemfdPanelHost,
        rendered_output_id: Option<OutputId>,
        rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
        include_software_cursor: bool,
        process_primary_work: bool,
    ) {
        if process_primary_work {
            // 0. Always drain any previously submitted non-blocking async recording readbacks first.
            self.drain_async_wgpu_recording_frames(panel_host, scene);
        }

        if state.core.is_locked() {
            scene.clear_frozen_frames();
            if let Some(ev) = self.abort_all_for_session_lock() {
                state.shell.send_capture_event(&ev);
            }
            return;
        }

        // 0b. Snapshot live output(s) BEFORE opening `capture-overlay` (so client popovers,
        //     `xdg_popup`s, X11 override-redirect menus, and Overview stay intact in the frozen
        //     frame even if toolkits dismiss on subsequent focus loss).
        if process_primary_work && self.has_pending_freeze() {
            let open_overlay_on_fallback = matches!(
                self.frozen_phase,
                FrozenCapturePhase::PendingFreeze {
                    open_overlay_after_freeze: true,
                }
            );
            match scene.capture_frozen_frames_for_state(state, panel_host) {
                Ok(()) => {
                    let open_overlay =
                        self.mark_frozen(state.shell.is_capture_overlay_visible(), Instant::now());
                    if open_overlay && state.shell.is_connected() {
                        let args_json = serde_json::json!({
                            "mode": CaptureOverlayMode::Screenshot.as_str()
                        })
                        .to_string();
                        state.shell.send_capture_command("overlay", &args_json);
                    }
                    state.needs_redraw = true;
                }
                Err(err) => {
                    warn!(
                        error = %err,
                        "failed to snapshot frozen screenshot frame; falling back to live overlay"
                    );
                    self.clear_freeze_immediately();
                    scene.clear_frozen_frames();
                    if open_overlay_on_fallback && state.shell.is_connected() {
                        let args_json = serde_json::json!({
                            "mode": CaptureOverlayMode::Screenshot.as_str()
                        })
                        .to_string();
                        state.shell.send_capture_command("overlay", &args_json);
                    }
                }
            }
        }

        let out_size = state.core.output_size();
        let out_w = u32::try_from(out_size.width.max(1)).unwrap_or(1);
        let out_h = u32::try_from(out_size.height.max(1)).unwrap_or(1);
        let output_dims = (out_w, out_h);

        // 1. Drain pending instant screenshots synchronously via frozen snapshot (when active for
        //    Region/FullScreen) or live `read_region_sync`.
        if process_primary_work {
            let screenshots = std::mem::take(&mut self.pending_screenshots);
            for req in screenshots {
                let crop = clamp_region_to_crop(req.region, out_w, out_h);
                let frozen_res = if req.only_window.is_none() && self.is_frozen() {
                    scene.read_frozen_screenshot_sync(
                        state,
                        panel_host,
                        crop,
                        output_dims,
                        req.include_cursor,
                    )
                } else {
                    None
                };
                let capture_res = match frozen_res {
                    Some(res) => res,
                    None => {
                        let opts = StageBRenderOptions {
                            include_cursor: req.include_cursor,
                            exclude_capture_ui: true,
                            only_window: req.only_window,
                            target_source_key: None,
                        };
                        scene.capture_region_sync_for_state(
                            state,
                            panel_host,
                            rendered_output,
                            output_dims,
                            crop,
                            opts,
                            include_software_cursor,
                        )
                    }
                };
                match capture_res {
                    Ok(result) => {
                        spawn_png_encoder_worker(
                            result.rgba,
                            result.width,
                            result.height,
                            req.save_path,
                            req.copy_to_clipboard,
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

            if self.should_release_frozen_textures(
                state.shell.is_capture_overlay_visible(),
                state.shell.is_connected(),
                Instant::now(),
            ) {
                self.clear_freeze_immediately();
                if scene.clear_frozen_frames() {
                    state.needs_redraw = true;
                }
            }
        }

        // 2. Fulfill pending `zwlr_screencopy_frame_v1` requests synchronously (zero-copy DMA-BUF
        //    when client supplied a linux-dmabuf wl_buffer, else wl_shm readback).
        let ready_ids: Vec<ScreencopyFrameId> = self
            .screencopy_frames
            .iter()
            .filter_map(|(&id, spec)| {
                let _ = spec.pending_buffer.as_ref()?;
                if !process_primary_work && rendered_output_id != Some(spec.target_output_id) {
                    return None;
                }
                Some(id)
            })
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
            let Some(target_spec) = state
                .outputs
                .get(spec.target_output_id)
                .filter(|out| out.is_independent())
                .map(output_render_target_spec)
            else {
                debug!(
                    output = %spec.target_output_name,
                    "failing zwlr_screencopy frame: target wl_output is no longer active"
                );
                spec.resource.failed();
                continue;
            };

            let (target_w, target_h) = target_spec.physical_size;
            if (target_w, target_h) != spec.output_size
                || target_spec.transform != spec.output_transform
            {
                debug!(
                    output = %spec.target_output_name,
                    expected_size = ?spec.output_size,
                    actual_size = ?(target_w, target_h),
                    expected_transform = ?spec.output_transform,
                    actual_transform = ?target_spec.transform,
                    "failing zwlr_screencopy frame: target output geometry or transform changed before copy"
                );
                spec.resource.failed();
                continue;
            }
            let crop = clamp_region_to_crop(spec.region, target_w, target_h);
            let opts = StageBRenderOptions {
                include_cursor: spec.overlay_cursor,
                exclude_capture_ui: true,
                only_window: None,
                target_source_key: None,
            };

            match get_dmabuf(&buffer) {
                Ok(dmabuf) => {
                    fulfill_screencopy_dmabuf_frame(
                        state,
                        scene,
                        panel_host,
                        rendered_output,
                        rendered_output_id,
                        target_spec,
                        crop,
                        opts,
                        include_software_cursor,
                        &spec,
                        dmabuf,
                    );
                }
                Err(_) => match scene.capture_region_sync_for_output(
                    state,
                    panel_host,
                    rendered_output,
                    rendered_output_id,
                    target_spec,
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
                        warn!(
                            output = %spec.target_output_name,
                            error = %err,
                            "zwlr_screencopy wgpu wl_shm capture failed"
                        );
                        spec.resource.failed();
                    }
                },
            }
        }

        if !process_primary_work {
            return;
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
                target_source_key: None,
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
/// are adjusted to even integers `>= 2` while remaining strictly within `output_size`.
///
/// # Errors
/// Returns an error if `output_size` is non-positive (or smaller than `2x2` when
/// `even_dimensions` is `true`), if a target window does not exist or has empty geometry, if a
/// target region has zero width or height, or if the target does not intersect `output_size`.
pub fn resolve_target_region(
    target: CaptureTarget,
    output_size: CoreSize,
    windows: &[WindowSummary],
    even_dimensions: bool,
) -> Result<([i32; 4], Option<WindowId>), String> {
    let out_w = output_size.width;
    let out_h = output_size.height;
    if out_w <= 0 || out_h <= 0 {
        return Err(format!(
            "capture output dimensions must be positive (got {out_w}x{out_h})"
        ));
    }
    if even_dimensions && (out_w < 2 || out_h < 2) {
        return Err(format!(
            "capture output dimensions must be at least 2x2 for even-dimension video capture (got {out_w}x{out_h})"
        ));
    }

    let out_w_i64 = i64::from(out_w);
    let out_h_i64 = i64::from(out_h);

    let (raw_bounds, only_window) = match target {
        CaptureTarget::FullScreen => ([0_i64, 0_i64, out_w_i64, out_h_i64], None),
        CaptureTarget::Region {
            x,
            y,
            width,
            height,
        } => {
            if width == 0 || height == 0 {
                return Err("capture region width and height must be positive".to_owned());
            }
            let rx0 = i64::from(x);
            let ry0 = i64::from(y);
            (
                [rx0, ry0, rx0 + i64::from(width), ry0 + i64::from(height)],
                None,
            )
        }
        CaptureTarget::Window { id } => {
            let win = windows
                .iter()
                .find(|w| w.id == id)
                .ok_or_else(|| format!("window {id} not found for capture"))?;
            if win.stashed {
                return Err(format!("window {id} is stashed"));
            }
            if win.geometry[2] <= 0 || win.geometry[3] <= 0 {
                return Err(format!("window {id} has no visible geometry to capture"));
            }
            let rx0 = i64::from(win.geometry[0]);
            let ry0 = i64::from(win.geometry[1]);
            (
                [
                    rx0,
                    ry0,
                    rx0 + i64::from(win.geometry[2]),
                    ry0 + i64::from(win.geometry[3]),
                ],
                Some(WindowId(id)),
            )
        }
    };

    let ix0 = raw_bounds[0].max(0);
    let iy0 = raw_bounds[1].max(0);
    let ix1 = raw_bounds[2].min(out_w_i64);
    let iy1 = raw_bounds[3].min(out_h_i64);

    if ix1 <= ix0 || iy1 <= iy0 {
        return Err("capture target does not intersect output bounds".to_owned());
    }

    let x0 =
        i32::try_from(ix0).map_err(|_| "resolved capture origin x out of i32 range".to_owned())?;
    let y0 =
        i32::try_from(iy0).map_err(|_| "resolved capture origin y out of i32 range".to_owned())?;
    let mut w = i32::try_from(ix1 - ix0)
        .map_err(|_| "resolved capture width out of i32 range".to_owned())?;
    let mut h = i32::try_from(iy1 - iy0)
        .map_err(|_| "resolved capture height out of i32 range".to_owned())?;

    if even_dimensions {
        w = (w & !1).max(2);
        h = (h & !1).max(2);
        let x = x0.min(out_w - w);
        let y = y0.min(out_h - h);
        return Ok(([x, y, w, h], only_window));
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

pub(crate) fn synthetic_rgba_frame(width: u32, height: u32) -> Vec<u8> {
    // Dark slate background matching `kylver-tokens` `surface.base` defaults.
    const HEADLESS_BG_RGB: [u8; 3] = [15, 18, 26];
    let mut rgba = vec![0_u8; (width as usize) * (height as usize) * 4];
    for px in rgba.as_chunks_mut::<4>().0 {
        px[0] = HEADLESS_BG_RGB[0];
        px[1] = HEADLESS_BG_RGB[1];
        px[2] = HEADLESS_BG_RGB[2];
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
            let _ = tx.send(AsyncCaptureCompletion::ScreenshotSaved {
                path: save_path.to_string_lossy().into_owned(),
                width,
                height,
                png_bytes: copy_to_clipboard.then_some(png_bytes),
            });
        });
}

fn probe_ffmpeg_encoder() -> String {
    let output = crate::rlimit::command("ffmpeg")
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
    let out = crate::rlimit::command("pactl")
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
    let mut cmd = crate::rlimit::command("ffmpeg");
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

pub(crate) fn output_render_target_spec(managed: &ManagedOutput) -> OutputRenderTargetSpec {
    let scale =
        f32::from(u16::try_from(managed.info.scale_120.clamp(60, 480)).unwrap_or(120)) / 120.0;
    OutputRenderTargetSpec {
        output_id: managed.id,
        logical_rect: managed.logical_rect,
        physical_size: (managed.info.width.max(1), managed.info.height.max(1)),
        scale,
        transform: OutputTransform::from_quarter_turns(managed.info.transform),
        mirror_source: managed.mirror_of,
        color_matrix: None,
    }
}

/// Validates an output-local logical capture region `(x, y, width, height)` against
/// `logical_size` and maps it into output-local physical pixels within `physical_size` under
/// `scale` and `transform` (matching [`kylver_gpu::logical_rect_to_physical_transformed`]).
///
/// Returns `None` if `width <= 0 || height <= 0`, if `(x, y)` is negative, or if the region
/// extends outside `[0..logical_size.width, 0..logical_size.height]` (including overflow).
#[must_use]
pub(crate) fn validate_and_scale_screencopy_region(
    region: [i32; 4],
    logical_size: CoreSize,
    physical_size: (u32, u32),
    scale: f32,
    transform: OutputTransform,
) -> Option<[i32; 4]> {
    let [x, y, width, height] = region;
    if width <= 0 || height <= 0 {
        return None;
    }
    let log_w = i64::from(logical_size.width.max(1));
    let log_h = i64::from(logical_size.height.max(1));
    let x0 = i64::from(x);
    let y0 = i64::from(y);
    let x1 = x0.checked_add(i64::from(width))?;
    let y1 = y0.checked_add(i64::from(height))?;
    if x0 < 0 || y0 < 0 || x1 > log_w || y1 > log_h {
        return None;
    }

    let phys_w = i64::from(physical_size.0.max(1));
    let phys_h = i64::from(physical_size.1.max(1));
    if transform == OutputTransform::Normal && phys_w == log_w && phys_h == log_h {
        return Some([x, y, width, height]);
    }

    let phys_rect = logical_rect_to_physical_transformed(
        CoreRect::new(x as f32, y as f32, width as f32, height as f32),
        [log_w as f32, log_h as f32],
        (physical_size.0.max(1), physical_size.1.max(1)),
        scale,
        transform,
    );
    if phys_rect.width <= 0.0 || phys_rect.height <= 0.0 {
        return None;
    }
    // Absorb minor f32 rounding noise (< 1e-3 px up to 8K) without altering genuine fractional
    // pixel coverage (minimum scale_120 step is 1/120 ~= 0.0083 px).
    const EPS: f32 = 1e-3;
    let px0 = ((phys_rect.x + EPS).floor() as i64).clamp(0, phys_w - 1);
    let py0 = ((phys_rect.y + EPS).floor() as i64).clamp(0, phys_h - 1);
    let px1 = ((phys_rect.x + phys_rect.width - EPS).ceil() as i64).clamp(px0 + 1, phys_w);
    let py1 = ((phys_rect.y + phys_rect.height - EPS).ceil() as i64).clamp(py0 + 1, phys_h);
    Some([
        i32::try_from(px0).ok()?,
        i32::try_from(py0).ok()?,
        i32::try_from(px1 - px0).ok()?,
        i32::try_from(py1 - py0).ok()?,
    ])
}

fn monotonic_timestamp_parts() -> (u32, u32, u32) {
    let now = Duration::from(Clock::<Monotonic>::new().now());
    let secs = now.as_secs();
    let tv_sec_hi = (secs >> 32) as u32;
    let tv_sec_lo = (secs & 0xffff_ffff) as u32;
    let tv_nsec = now.subsec_nanos();
    (tv_sec_hi, tv_sec_lo, tv_nsec)
}

fn emit_screencopy_ready(
    resource: &ZwlrScreencopyFrameV1,
    width: u32,
    height: u32,
    with_damage: bool,
) {
    resource.flags(ScreencopyFlags::empty());
    if with_damage && resource.version() >= 2 {
        resource.damage(0, 0, width, height);
    }
    let (tv_sec_hi, tv_sec_lo, tv_nsec) = monotonic_timestamp_parts();
    resource.ready(tv_sec_hi, tv_sec_lo, tv_nsec);
}

/// Returns `true` when `dmabuf` has compatible orientation/layout flags for top-down zero-copy
/// `zwlr_screencopy_v1` blits.
///
/// Smithay 0.7 exposes `DmabufFlags::Y_INVERT` via [`smithay::backend::allocator::dmabuf::Dmabuf::y_inverted`]
/// (other `DmabufInternal::flags` bits are crate-private in smithay 0.7). Because
/// [`kylver_gpu::DmabufCaptureBlitter`] writes top-down frames and signals
/// `ScreencopyFlags::empty()`, Y-inverted destination buffers are rejected cleanly.
#[must_use]
pub(crate) fn screencopy_dmabuf_flags_supported(
    dmabuf: &smithay::backend::allocator::dmabuf::Dmabuf,
) -> bool {
    !dmabuf.y_inverted()
}

#[expect(
    clippy::too_many_arguments,
    reason = "zero-copy DMA-BUF screencopy fulfillment threads compositor state, scene host, panel host, rendered output, target spec, crop, options, cursor flag, frame spec, and validated Dmabuf"
)]
fn fulfill_screencopy_dmabuf_frame(
    state: &mut KylverState,
    scene: &mut StageBSceneHost,
    panel_host: &mut MemfdPanelHost,
    rendered_output: Option<(&wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
    rendered_output_id: Option<OutputId>,
    target_spec: OutputRenderTargetSpec,
    crop: CaptureCropRect,
    opts: StageBRenderOptions,
    include_software_cursor: bool,
    spec: &ScreencopyFrameSpec,
    dmabuf: &smithay::backend::allocator::dmabuf::Dmabuf,
) {
    if !screencopy_dmabuf_flags_supported(dmabuf) {
        warn!(
            output = %spec.target_output_name,
            y_inverted = dmabuf.y_inverted(),
            "failing zwlr_screencopy DMA-BUF frame: unsupported Y_INVERT DMA-BUF flag"
        );
        spec.resource.failed();
        return;
    }

    let Ok(buf_w) = u32::try_from(dmabuf.size().w) else {
        spec.resource.failed();
        return;
    };
    let Ok(buf_h) = u32::try_from(dmabuf.size().h) else {
        spec.resource.failed();
        return;
    };
    if buf_w != crop.width || buf_h != crop.height {
        warn!(
            output = %spec.target_output_name,
            buf_w,
            buf_h,
            expected_w = crop.width,
            expected_h = crop.height,
            "failing zwlr_screencopy DMA-BUF frame: buffer size mismatch"
        );
        spec.resource.failed();
        return;
    }

    let num_planes = dmabuf.num_planes();
    if num_planes == 0 || num_planes > MAX_DMABUF_PLANES {
        warn!(
            output = %spec.target_output_name,
            num_planes,
            "failing zwlr_screencopy DMA-BUF frame: unsupported plane count"
        );
        spec.resource.failed();
        return;
    }

    let mut planes = Vec::with_capacity(num_planes);
    for ((fd, offset), stride) in dmabuf.handles().zip(dmabuf.offsets()).zip(dmabuf.strides()) {
        planes.push(DmabufPlaneDesc { fd, offset, stride });
    }
    if planes.len() != num_planes {
        spec.resource.failed();
        return;
    }

    let fmt = dmabuf.format();
    let dst_desc = ScanoutDmabufDesc {
        width: buf_w,
        height: buf_h,
        fourcc: fmt.code as u32,
        modifier: u64::from(fmt.modifier),
        planes: &planes,
    };

    match scene.capture_dmabuf_for_output(
        state,
        panel_host,
        rendered_output,
        rendered_output_id,
        target_spec,
        crop,
        opts,
        include_software_cursor,
        &dst_desc,
    ) {
        Ok(_report) => {
            emit_screencopy_ready(&spec.resource, crop.width, crop.height, spec.with_damage);
        }
        Err(err) => {
            warn!(
                output = %spec.target_output_name,
                error = %err,
                "zwlr_screencopy zero-copy DMA-BUF blit failed"
            );
            spec.resource.failed();
        }
    }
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
            emit_screencopy_ready(resource, width, height, with_damage);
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
pub(crate) fn write_rgba_to_shm_argb8888(
    buffer: &WlBuffer,
    rgba: &[u8],
    width: u32,
    height: u32,
) -> Result<(), String> {
    let expected_w = i32::try_from(width).map_err(|_| "capture width overflow".to_owned())?;
    let expected_h = i32::try_from(height).map_err(|_| "capture height overflow".to_owned())?;

    let row_bytes = (width as usize)
        .checked_mul(4)
        .ok_or_else(|| "capture row bytes overflow".to_owned())?;
    let expected_rgba_len = row_bytes
        .checked_mul(height as usize)
        .ok_or_else(|| "capture byte size overflow".to_owned())?;
    if rgba.len() < expected_rgba_len {
        return Err(format!(
            "source RGBA slice too small: got {} bytes, need {expected_rgba_len}",
            rgba.len()
        ));
    }

    let mut row_scratch = vec![0_u8; row_bytes];
    with_buffer_contents_mut(buffer, |ptr, pool_len, data| {
        if data.width != expected_w || data.height != expected_h {
            return Err(format!(
                "buffer size {}x{} does not match capture {}x{}",
                data.width, data.height, expected_w, expected_h
            ));
        }
        let offset = usize::try_from(data.offset).map_err(|_| "negative shm offset".to_owned())?;
        let stride = usize::try_from(data.stride).map_err(|_| "negative shm stride".to_owned())?;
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

        let is_abgr = data.format == wl_shm::Format::Abgr8888;
        let is_xbgr = data.format == wl_shm::Format::Xbgr8888;
        let force_opaque = matches!(
            data.format,
            wl_shm::Format::Xrgb8888 | wl_shm::Format::Xbgr8888
        );
        for y in 0..(height as usize) {
            let src_row = &rgba[y * row_bytes..(y + 1) * row_bytes];
            let dst_offset = offset + y * stride;
            let dst_ptr = ptr.wrapping_add(dst_offset);
            if is_abgr {
                // SAFETY: `dst_offset + row_bytes <= required <= pool_len`, and `src_row` is a
                // disjoint Rust slice. Writing through raw pointer avoids creating `&mut [u8]` over
                // client-mapped shared memory.
                unsafe {
                    std::ptr::copy_nonoverlapping(src_row.as_ptr(), dst_ptr, row_bytes);
                }
            } else {
                for (src_px, dst_px) in src_row
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(row_scratch.as_chunks_mut::<4>().0.iter_mut())
                {
                    if is_xbgr {
                        dst_px[0] = src_px[0]; // R
                        dst_px[1] = src_px[1]; // G
                        dst_px[2] = src_px[2]; // B
                        dst_px[3] = 0xff; // X
                    } else {
                        dst_px[0] = src_px[2]; // B
                        dst_px[1] = src_px[1]; // G
                        dst_px[2] = src_px[0]; // R
                        dst_px[3] = if force_opaque { 0xff } else { src_px[3] }; // A/X
                    }
                }
                // SAFETY: `dst_offset + row_bytes <= required <= pool_len`, and `row_scratch` is a
                // disjoint local scratch buffer.
                unsafe {
                    std::ptr::copy_nonoverlapping(row_scratch.as_ptr(), dst_ptr, row_bytes);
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
                Some((x, y, width, height)),
            ),
            zwlr_screencopy_manager_v1::Request::Destroy | _ => return,
        };

        let id = state.capture.allocate_screencopy_id();
        let frame_res = data_init.init(frame_new, id);
        if state.core.is_locked() {
            debug!("rejecting zwlr_screencopy_v1 request while session is locked");
            frame_res.failed();
            return;
        }

        let Some(managed) = state
            .outputs
            .output_by_resource(&output)
            .filter(|out| out.is_independent())
        else {
            debug!("rejecting zwlr_screencopy_v1 request: wl_output is inactive or unknown");
            frame_res.failed();
            return;
        };

        let target_spec = output_render_target_spec(managed);
        let target_output_id = managed.id;
        let target_output_name = managed.info.name.clone();
        let output_size = target_spec.physical_size;
        let output_scale = target_spec.scale;
        let output_transform = target_spec.transform;
        let logical_size = managed.logical_size();
        let region = match requested_region {
            None => {
                let Ok(phys_w) = i32::try_from(output_size.0) else {
                    frame_res.failed();
                    return;
                };
                let Ok(phys_h) = i32::try_from(output_size.1) else {
                    frame_res.failed();
                    return;
                };
                [0, 0, phys_w, phys_h]
            }
            Some((x, y, width, height)) => {
                let Some(validated) = validate_and_scale_screencopy_region(
                    [x, y, width, height],
                    logical_size,
                    output_size,
                    output_scale,
                    output_transform,
                ) else {
                    debug!(
                        output = %target_output_name,
                        x,
                        y,
                        width,
                        height,
                        ?logical_size,
                        ?output_transform,
                        "rejecting zwlr_screencopy_v1 request: region is invalid or out of bounds"
                    );
                    frame_res.failed();
                    return;
                };
                validated
            }
        };

        let width = u32::try_from(region[2].max(1)).unwrap_or(1);
        let height = u32::try_from(region[3].max(1)).unwrap_or(1);
        let Some(stride) = width.checked_mul(4) else {
            debug!(
                output = %target_output_name,
                width,
                "rejecting zwlr_screencopy_v1 request: stride overflow"
            );
            frame_res.failed();
            return;
        };

        frame_res.buffer(wl_shm::Format::Argb8888, width, height, stride);
        if frame_res.version() >= 3 {
            for fmt in state.capture_dmabuf_formats() {
                if matches!(fmt.fourcc, DRM_FORMAT_ARGB8888 | DRM_FORMAT_XRGB8888) {
                    frame_res.linux_dmabuf(fmt.fourcc, width, height);
                }
            }
            frame_res.buffer_done();
        }

        state.capture.screencopy_frames.insert(
            id,
            ScreencopyFrameSpec {
                resource: frame_res,
                target_output_id,
                target_output_name,
                output_size,
                output_transform,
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
                if state.core.is_locked() {
                    state.capture.screencopy_frames.remove(id);
                    resource.failed();
                } else if let Some(spec) = state.capture.screencopy_frames.get_mut(id) {
                    if spec.pending_buffer.is_some() {
                        state.capture.screencopy_frames.remove(id);
                        resource.post_error(
                            zwlr_screencopy_frame_v1::Error::AlreadyUsed,
                            "copy has already been requested on this screencopy frame",
                        );
                        return;
                    }
                    spec.pending_buffer = Some(buffer);
                    spec.with_damage = false;
                    state.needs_redraw = true;
                } else {
                    resource.failed();
                }
            }
            zwlr_screencopy_frame_v1::Request::CopyWithDamage { buffer } => {
                if state.core.is_locked() {
                    state.capture.screencopy_frames.remove(id);
                    resource.failed();
                } else if let Some(spec) = state.capture.screencopy_frames.get_mut(id) {
                    if spec.pending_buffer.is_some() {
                        state.capture.screencopy_frames.remove(id);
                        resource.post_error(
                            zwlr_screencopy_frame_v1::Error::AlreadyUsed,
                            "copy has already been requested on this screencopy frame",
                        );
                        return;
                    }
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
            maximized: false,
            urgent: false,
            geometry: [12, 48, 940, 1020],
            ..WindowSummary::default()
        }];
        let (rect, win) =
            resolve_target_region(CaptureTarget::Window { id: 42 }, out, &windows, false)
                .expect("window should resolve");
        assert_eq!(rect, [12, 48, 940, 1020]);
        assert_eq!(win, Some(WindowId(42)));

        // Stashed windows must be rejected so capture never crops stale pre-stash coordinates.
        let stashed_windows = vec![WindowSummary {
            id: 99,
            app_id: "firefox".to_owned(),
            title: "Stashed".to_owned(),
            workspace_id: 2,
            geometry: [12, 48, 940, 1020],
            stashed: true,
            suspend_state: "process_frozen".to_owned(),
            ..WindowSummary::default()
        }];
        let err = resolve_target_region(
            CaptureTarget::Window { id: 99 },
            out,
            &stashed_windows,
            false,
        )
        .expect_err("stashed window must be rejected by resolve_target_region");
        assert!(
            err.contains("stashed"),
            "expected stashed rejection error, got: {err}"
        );
    }

    fn assert_valid_crop(rect: [i32; 4], out: CoreSize) {
        let crop = CaptureCropRect::new(
            u32::try_from(rect[0]).expect("x must be non-negative"),
            u32::try_from(rect[1]).expect("y must be non-negative"),
            u32::try_from(rect[2]).expect("width must be positive"),
            u32::try_from(rect[3]).expect("height must be positive"),
        );
        let src_size = (
            u32::try_from(out.width).expect("output width must be positive"),
            u32::try_from(out.height).expect("output height must be positive"),
        );
        crop.validate(src_size)
            .expect("resolved region must pass CaptureCropRect::validate");
    }

    fn window_with_geometry(id: u64, geometry: [i32; 4]) -> WindowSummary {
        WindowSummary {
            id,
            app_id: "foot".to_owned(),
            title: "Terminal".to_owned(),
            workspace_id: 1,
            focused: true,
            floating: false,
            fullscreen: false,
            maximized: false,
            urgent: false,
            geometry,
            ..WindowSummary::default()
        }
    }

    #[test]
    fn resolve_target_region_handles_1x1_and_small_outputs() {
        let one_by_one = CoreSize::new(1, 1);
        let (rect, win) = resolve_target_region(CaptureTarget::FullScreen, one_by_one, &[], false)
            .expect("1x1 fullscreen screenshot should resolve");
        assert_eq!(rect, [0, 0, 1, 1]);
        assert!(win.is_none());
        assert_valid_crop(rect, one_by_one);

        // Even-dimension video capture requires at least 2x2 output bounds.
        for small in [
            CoreSize::new(1, 1),
            CoreSize::new(1, 100),
            CoreSize::new(100, 1),
        ] {
            let err = resolve_target_region(CaptureTarget::FullScreen, small, &[], true)
                .expect_err("sub-2x2 output must fail when even_dimensions is true");
            assert!(err.contains("2x2"), "unexpected error: {err}");
        }
    }

    #[test]
    fn resolve_target_region_rejects_non_positive_outputs() {
        for invalid in [
            CoreSize::new(0, 0),
            CoreSize::new(0, 1080),
            CoreSize::new(1920, 0),
            CoreSize::new(-10, 1080),
            CoreSize::new(1920, -10),
            CoreSize::new(i32::MIN, i32::MIN),
        ] {
            for even_dimensions in [false, true] {
                assert!(
                    resolve_target_region(
                        CaptureTarget::FullScreen,
                        invalid,
                        &[],
                        even_dimensions,
                    )
                    .is_err(),
                    "non-positive output {invalid:?} (even={even_dimensions}) must fail"
                );
            }
        }
    }

    #[test]
    fn resolve_target_region_rejects_disjoint_and_touching_regions() {
        let out = CoreSize::new(1920, 1080);
        let disjoint_regions = [
            // Completely off-screen in every direction
            (-500, 100, 100, 100),
            (5000, 100, 100, 100),
            (100, -500, 100, 100),
            (100, 5000, 100, 100),
            (-500, -500, 100, 100),
            (5000, 5000, 100, 100),
            // Touching output edges with zero overlap
            (-100, 0, 100, 100),
            (0, -100, 100, 100),
            (1920, 0, 100, 100),
            (0, 1080, 100, 100),
            // Large u32 width that still terminates right at x = 0
            (i32::MIN, 0, 0x8000_0000, 100),
            // Positive overflow beyond i32::MAX while starting past out_w
            (i32::MAX - 10, 0, u32::MAX, 100),
        ];

        for (x, y, width, height) in disjoint_regions {
            for even_dimensions in [false, true] {
                let res = resolve_target_region(
                    CaptureTarget::Region {
                        x,
                        y,
                        width,
                        height,
                    },
                    out,
                    &[],
                    even_dimensions,
                );
                assert!(
                    res.is_err(),
                    "disjoint region ({x}, {y}, {width}, {height}) (even={even_dimensions}) must fail, got {res:?}"
                );
            }
        }
    }

    #[test]
    fn resolve_target_region_rejects_offscreen_windows_and_clips_partial_windows() {
        let out = CoreSize::new(1920, 1080);
        let offscreen_geometries = [
            [-400, 100, 300, 200],
            [2000, 100, 300, 200],
            [100, -400, 300, 200],
            [100, 1200, 300, 200],
            [-300, 0, 300, 200],
            [1920, 0, 300, 200],
        ];
        for (idx, geom) in offscreen_geometries.into_iter().enumerate() {
            let id = u64::try_from(idx + 1).expect("index fits in u64");
            let windows = vec![window_with_geometry(id, geom)];
            for even_dimensions in [false, true] {
                let res = resolve_target_region(
                    CaptureTarget::Window { id },
                    out,
                    &windows,
                    even_dimensions,
                );
                assert!(
                    res.is_err(),
                    "off-screen window {geom:?} (even={even_dimensions}) must fail, got {res:?}"
                );
            }
        }

        // Partially overlapping window clips to its visible intersection.
        let windows = vec![window_with_geometry(7, [-100, 50, 300, 200])];
        let (rect, win) =
            resolve_target_region(CaptureTarget::Window { id: 7 }, out, &windows, false)
                .expect("partially visible window should resolve");
        assert_eq!(rect, [0, 50, 200, 200]);
        assert_eq!(win, Some(WindowId(7)));
        assert_valid_crop(rect, out);
    }

    #[test]
    fn resolve_target_region_handles_u32_max_spans_without_truncation() {
        let out = CoreSize::new(1920, 1080);
        for even_dimensions in [false, true] {
            let (rect, win) = resolve_target_region(
                CaptureTarget::Region {
                    x: -100,
                    y: -50,
                    width: u32::MAX,
                    height: u32::MAX,
                },
                out,
                &[],
                even_dimensions,
            )
            .expect("negative origin with u32::MAX span should cover full output");
            assert_eq!(rect, [0, 0, 1920, 1080]);
            assert!(win.is_none());
            assert_valid_crop(rect, out);
        }

        let (rect_min, _) = resolve_target_region(
            CaptureTarget::Region {
                x: i32::MIN,
                y: i32::MIN,
                width: u32::MAX,
                height: u32::MAX,
            },
            out,
            &[],
            false,
        )
        .expect("i32::MIN origin with u32::MAX span should cover full output");
        assert_eq!(rect_min, [0, 0, 1920, 1080]);
        assert_valid_crop(rect_min, out);

        let (rect_pos, _) = resolve_target_region(
            CaptureTarget::Region {
                x: 10,
                y: 20,
                width: u32::MAX,
                height: u32::MAX,
            },
            out,
            &[],
            false,
        )
        .expect("positive origin with u32::MAX span should clamp to output edge");
        assert_eq!(rect_pos, [10, 20, 1910, 1060]);
        assert_valid_crop(rect_pos, out);
    }

    #[test]
    fn resolve_target_region_even_dimensions_near_edges_stays_in_bounds() {
        let out = CoreSize::new(1920, 1080);
        // 1px overlap at bottom-right corner shifts left/up by 1 to produce an in-bounds 2x2 rect.
        let (corner, _) = resolve_target_region(
            CaptureTarget::Region {
                x: 1919,
                y: 1079,
                width: 100,
                height: 100,
            },
            out,
            &[],
            true,
        )
        .expect("1px corner overlap should adjust to in-bounds 2x2");
        assert_eq!(corner, [1918, 1078, 2, 2]);
        assert_valid_crop(corner, out);

        // Odd region near bottom-right corner rounds down to even dimensions without shifting past edge.
        let (near_edge, _) = resolve_target_region(
            CaptureTarget::Region {
                x: 1917,
                y: 1077,
                width: 3,
                height: 3,
            },
            out,
            &[],
            true,
        )
        .expect("3x3 region at edge should round down to 2x2");
        assert_eq!(near_edge, [1917, 1077, 2, 2]);
        assert_valid_crop(near_edge, out);

        // 1px overlap at top-left corner expands to [0, 0, 2, 2].
        let (top_left, _) = resolve_target_region(
            CaptureTarget::Region {
                x: -5,
                y: -5,
                width: 6,
                height: 6,
            },
            out,
            &[],
            true,
        )
        .expect("1px top-left overlap should adjust to [0, 0, 2, 2]");
        assert_eq!(top_left, [0, 0, 2, 2]);
        assert_valid_crop(top_left, out);

        // Odd 3x3 output with FullScreen and corner 1x1 region.
        let odd_out = CoreSize::new(3, 3);
        let (odd_full_even, _) =
            resolve_target_region(CaptureTarget::FullScreen, odd_out, &[], true)
                .expect("3x3 fullscreen with even_dimensions should resolve to 2x2");
        assert_eq!(odd_full_even, [0, 0, 2, 2]);
        assert_valid_crop(odd_full_even, odd_out);

        let (odd_full_raw, _) =
            resolve_target_region(CaptureTarget::FullScreen, odd_out, &[], false)
                .expect("3x3 fullscreen without even_dimensions should resolve to 3x3");
        assert_eq!(odd_full_raw, [0, 0, 3, 3]);
        assert_valid_crop(odd_full_raw, odd_out);

        let (odd_corner, _) = resolve_target_region(
            CaptureTarget::Region {
                x: 2,
                y: 2,
                width: 1,
                height: 1,
            },
            odd_out,
            &[],
            true,
        )
        .expect("1x1 corner on 3x3 output with even_dimensions should shift to [1, 1, 2, 2]");
        assert_eq!(odd_corner, [1, 1, 2, 2]);
        assert_valid_crop(odd_corner, odd_out);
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

    #[test]
    fn validate_and_scale_screencopy_region_checks_bounds_and_scales_hidpi() {
        // 1x Normal exact match.
        assert_eq!(
            validate_and_scale_screencopy_region(
                [10, 20, 100, 50],
                CoreSize::new(1920, 1080),
                (1920, 1080),
                1.0,
                OutputTransform::Normal,
            ),
            Some([10, 20, 100, 50])
        );
        // 2x HiDPI scale maps logical region into physical pixels.
        assert_eq!(
            validate_and_scale_screencopy_region(
                [10, 20, 100, 50],
                CoreSize::new(1920, 1080),
                (3840, 2160),
                2.0,
                OutputTransform::Normal,
            ),
            Some([20, 40, 200, 100])
        );
        // 1.5x fractional HiDPI scale (1280x720 logical -> 1920x1080 physical).
        assert_eq!(
            validate_and_scale_screencopy_region(
                [10, 20, 100, 50],
                CoreSize::new(1280, 720),
                (1920, 1080),
                1.5,
                OutputTransform::Normal,
            ),
            Some([15, 30, 150, 75])
        );
        // 1.25x fractional HiDPI scale (1536x864 logical -> 1920x1080 physical), non-integer origin/extent.
        assert_eq!(
            validate_and_scale_screencopy_region(
                [10, 20, 100, 50],
                CoreSize::new(1536, 864),
                (1920, 1080),
                1.25,
                OutputTransform::Normal,
            ),
            Some([12, 25, 126, 63])
        );
        // Rotate90: physical 1920x1080 -> logical 1080x1920.
        // Logical (10, 20, 100, 50) -> physical x=[20..70], y=[1080-110..1080-10]=[970..1070].
        assert_eq!(
            validate_and_scale_screencopy_region(
                [10, 20, 100, 50],
                CoreSize::new(1080, 1920),
                (1920, 1080),
                1.0,
                OutputTransform::Rotate90,
            ),
            Some([20, 970, 50, 100])
        );
        // Rotate180: physical 1920x1080 -> logical 1920x1080.
        // Logical (10, 20, 100, 50) -> physical x=[1810..1910], y=[1010..1060].
        assert_eq!(
            validate_and_scale_screencopy_region(
                [10, 20, 100, 50],
                CoreSize::new(1920, 1080),
                (1920, 1080),
                1.0,
                OutputTransform::Rotate180,
            ),
            Some([1810, 1010, 100, 50])
        );
        // Rotate270: physical 1920x1080 -> logical 1080x1920.
        // Logical (10, 20, 100, 50) -> physical x=[1920-70..1920-20]=[1850..1900], y=[10..110].
        assert_eq!(
            validate_and_scale_screencopy_region(
                [10, 20, 100, 50],
                CoreSize::new(1080, 1920),
                (1920, 1080),
                1.0,
                OutputTransform::Rotate270,
            ),
            Some([1850, 10, 50, 100])
        );
        // Rotate90 + 1.5x fractional HiDPI: physical 1920x1080 -> logical 720x1280.
        // Logical (10, 20, 100, 50) -> physical x=[30..105], y=[915..1065].
        assert_eq!(
            validate_and_scale_screencopy_region(
                [10, 20, 100, 50],
                CoreSize::new(720, 1280),
                (1920, 1080),
                1.5,
                OutputTransform::Rotate90,
            ),
            Some([30, 915, 75, 150])
        );
        // Zero/negative sizes, negative origin, out-of-bounds, and overflow all return None.
        assert_eq!(
            validate_and_scale_screencopy_region(
                [0, 0, 0, 10],
                CoreSize::new(1280, 720),
                (1280, 720),
                1.0,
                OutputTransform::Normal,
            ),
            None
        );
        assert_eq!(
            validate_and_scale_screencopy_region(
                [0, 0, 10, -5],
                CoreSize::new(1280, 720),
                (1280, 720),
                1.0,
                OutputTransform::Normal,
            ),
            None
        );
        assert_eq!(
            validate_and_scale_screencopy_region(
                [-1, 0, 10, 10],
                CoreSize::new(1280, 720),
                (1280, 720),
                1.0,
                OutputTransform::Normal,
            ),
            None
        );
        assert_eq!(
            validate_and_scale_screencopy_region(
                [1200, 0, 100, 10],
                CoreSize::new(1280, 720),
                (1280, 720),
                1.0,
                OutputTransform::Normal,
            ),
            None
        );
        assert_eq!(
            validate_and_scale_screencopy_region(
                [i32::MAX, 0, 10, 10],
                CoreSize::new(1280, 720),
                (1280, 720),
                1.0,
                OutputTransform::Normal,
            ),
            None
        );
    }

    #[test]
    fn zwlr_screencopy_honors_wl_output_blocks_sandboxed_advertises_dmabuf_and_fulfills_shm() {
        use std::{
            io::{Read, Seek, SeekFrom},
            os::{fd::AsFd, unix::net::UnixStream},
            sync::Mutex,
        };

        use kylver_gpu::{CaptureDmabufFormat, DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR};
        use kylver_protocol::ipc::OutputSummary;
        use smithay::{
            backend::allocator::{Format, Fourcc, Modifier},
            reexports::wayland_server::{Display, Resource as _},
        };
        use wayland_client::backend::{
            Backend, ObjectData, ObjectId as ClientObjectId,
            protocol::{Argument, Message},
        };
        use wayland_client::{
            Connection, Dispatch as ClientDispatch, Proxy, QueueHandle,
            protocol::{
                wl_buffer as c_wl_buffer, wl_output as c_wl_output, wl_registry,
                wl_shm as c_wl_shm, wl_shm_pool as c_wl_shm_pool,
            },
        };
        use wayland_protocols::wp::linux_dmabuf::zv1::client::{
            zwp_linux_buffer_params_v1, zwp_linux_dmabuf_v1,
        };

        use crate::state::ClientState;

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "wayland-sc-wp05-5".to_owned(),
            CoreSize::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        state.headless_mode = true;
        // Enable zwp_linux_dmabuf_v1 with linear ARGB8888 so we can construct a real client
        // DMA-BUF wl_buffer to verify clean DMA-BUF rejection/routing in headless mode.
        state.init_dmabuf(
            [Format {
                code: Fourcc::Argb8888,
                modifier: Modifier::Linear,
            }],
            None,
        );

        let hdmi_id = state.add_output(OutputSummary {
            name: "HDMI-A-1".to_owned(),
            make: "Test".to_owned(),
            model: "Secondary".to_owned(),
            description: "Test Secondary".to_owned(),
            x: 1280,
            y: 0,
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            scale_120: 120,
            transform: 0,
            enabled: true,
            focused: false,
            active_workspace: 2,
            ..OutputSummary::default()
        });

        #[derive(Default)]
        struct FrameLog {
            shm_buffer: Option<(u32, u32, u32)>,
            dmabuf_events: Vec<(u32, u32, u32)>,
            buffer_done: bool,
            ready_ts: Option<(u32, u32, u32)>,
            failed: bool,
        }
        struct FrameObjData(Arc<Mutex<FrameLog>>);
        impl ObjectData for FrameObjData {
            fn event(
                self: Arc<Self>,
                _backend: &Backend,
                msg: Message<ClientObjectId, std::os::fd::OwnedFd>,
            ) -> Option<Arc<dyn ObjectData>> {
                let mut log = self.0.lock().expect("lock frame log");
                match msg.opcode {
                    0 => {
                        if let [
                            Argument::Uint(_fmt),
                            Argument::Uint(w),
                            Argument::Uint(h),
                            Argument::Uint(stride),
                        ] = msg.args.as_slice()
                        {
                            log.shm_buffer = Some((*w, *h, *stride));
                        }
                    }
                    2 => {
                        if let [Argument::Uint(hi), Argument::Uint(lo), Argument::Uint(nsec)] =
                            msg.args.as_slice()
                        {
                            log.ready_ts = Some((*hi, *lo, *nsec));
                        }
                    }
                    3 => log.failed = true,
                    5 => {
                        // linux_dmabuf(format, width, height)
                        if let [Argument::Uint(fmt), Argument::Uint(w), Argument::Uint(h)] =
                            msg.args.as_slice()
                        {
                            log.dmabuf_events.push((*fmt, *w, *h));
                        }
                    }
                    6 => log.buffer_done = true,
                    _ => {}
                }
                None
            }
            fn destroyed(&self, _: ClientObjectId) {}
        }

        struct NoopObjData;
        impl ObjectData for NoopObjData {
            fn event(
                self: Arc<Self>,
                _: &Backend,
                _: Message<ClientObjectId, std::os::fd::OwnedFd>,
            ) -> Option<Arc<dyn ObjectData>> {
                None
            }
            fn destroyed(&self, _: ClientObjectId) {}
        }

        #[derive(Default)]
        struct ProbeClient {
            shm: Option<c_wl_shm::WlShm>,
            dmabuf: Option<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1>,
            outputs: Vec<(c_wl_output::WlOutput, Option<String>)>,
            sc_global: Option<(u32, u32)>,
        }
        impl ClientDispatch<wl_registry::WlRegistry, ()> for ProbeClient {
            fn event(
                s: &mut Self,
                reg: &wl_registry::WlRegistry,
                ev: wl_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    match interface.as_str() {
                        "wl_shm" => s.shm = Some(reg.bind(name, version.min(1), qh, ())),
                        "zwp_linux_dmabuf_v1" => {
                            s.dmabuf = Some(reg.bind(name, version.min(4), qh, ()));
                        }
                        "wl_output" => {
                            let idx = s.outputs.len();
                            let out = reg.bind(name, version.min(4), qh, idx);
                            s.outputs.push((out, None));
                        }
                        "zwlr_screencopy_manager_v1" => {
                            s.sc_global = Some((name, version.min(3)));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl ClientDispatch<c_wl_shm::WlShm, ()> for ProbeClient {
            fn event(
                _: &mut Self,
                _: &c_wl_shm::WlShm,
                _: c_wl_shm::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl ClientDispatch<c_wl_shm_pool::WlShmPool, ()> for ProbeClient {
            fn event(
                _: &mut Self,
                _: &c_wl_shm_pool::WlShmPool,
                _: c_wl_shm_pool::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl ClientDispatch<c_wl_buffer::WlBuffer, ()> for ProbeClient {
            fn event(
                _: &mut Self,
                _: &c_wl_buffer::WlBuffer,
                _: c_wl_buffer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl ClientDispatch<zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1, ()> for ProbeClient {
            fn event(
                _: &mut Self,
                _: &zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1,
                _: zwp_linux_dmabuf_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl ClientDispatch<zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1, ()> for ProbeClient {
            fn event(
                _: &mut Self,
                _: &zwp_linux_buffer_params_v1::ZwpLinuxBufferParamsV1,
                _: zwp_linux_buffer_params_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl ClientDispatch<c_wl_output::WlOutput, usize> for ProbeClient {
            fn event(
                s: &mut Self,
                _: &c_wl_output::WlOutput,
                ev: c_wl_output::Event,
                idx: &usize,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let c_wl_output::Event::Name { name } = ev
                    && let Some(slot) = s.outputs.get_mut(*idx)
                {
                    slot.1 = Some(name);
                }
            }
        }

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut wayland_client::EventQueue<ProbeClient>,
                    client: &mut ProbeClient| {
            for _ in 0..8 {
                conn.flush().expect("flush");
                display.dispatch_clients(state).expect("srv dispatch");
                display.flush_clients().expect("srv flush");
                if let Some(g) = conn.prepare_read() {
                    let _ = g.read();
                }
                queue.dispatch_pending(client).expect("cli dispatch");
            }
        };

        // 1. Insert normal client first so we have a real `creator_client_id` for the sandboxed
        //    security context client.
        let (srv_sock, cli_sock) = UnixStream::pair().expect("normal pair");
        let cli_handle = display
            .handle()
            .insert_client(srv_sock, Arc::new(ClientState::default()))
            .expect("insert normal client");

        // Sandboxed client MUST NOT see `zwlr_screencopy_manager_v1`.
        let (sb_srv, sb_cli) = UnixStream::pair().expect("sandbox pair");
        let _sb_handle = display
            .handle()
            .insert_client(
                sb_srv,
                Arc::new(ClientState::sandboxed(
                    smithay::wayland::security_context::SecurityContext {
                        sandbox_engine: Some("flatpak".to_owned()),
                        app_id: Some("org.example.Sandboxed".to_owned()),
                        instance_id: None,
                        creator_client_id: cli_handle.id(),
                    },
                )),
            )
            .expect("insert sandboxed client");
        let sb_conn = Connection::from_socket(sb_cli).expect("sb conn");
        let mut sb_queue = sb_conn.new_event_queue::<ProbeClient>();
        let _sb_reg = sb_conn.display().get_registry(&sb_queue.handle(), ());
        let mut sb_client = ProbeClient::default();
        pump(
            &mut display,
            &mut state,
            &sb_conn,
            &mut sb_queue,
            &mut sb_client,
        );
        assert!(
            sb_client.sc_global.is_none(),
            "sandboxed client must not see zwlr_screencopy_manager_v1"
        );

        // 2. Normal client binds `zwlr_screencopy_manager_v1` v3 and both `wl_output`s.
        let conn = Connection::from_socket(cli_sock).expect("conn");
        let mut queue = conn.new_event_queue::<ProbeClient>();
        let qh = queue.handle();
        let reg = conn.display().get_registry(&qh, ());
        let mut client = ProbeClient::default();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let (sc_name, sc_ver) = client.sc_global.expect("screencopy global");
        assert_eq!(sc_ver, 3);
        let hdmi_out = client
            .outputs
            .iter()
            .find_map(|(o, name)| (name.as_deref() == Some("HDMI-A-1")).then(|| o.clone()))
            .expect("HDMI-A-1 wl_output bound");

        let backend = conn.backend();
        let mgr_id = backend
            .send_request(
                Message {
                    sender_id: reg.id(),
                    opcode: 0,
                    args: [
                        Argument::Uint(sc_name),
                        Argument::Str(Some(Box::new(
                            std::ffi::CString::new("zwlr_screencopy_manager_v1").expect("cstr"),
                        ))),
                        Argument::Uint(sc_ver),
                        Argument::NewId(ClientObjectId::null()),
                    ]
                    .into_iter()
                    .collect(),
                },
                Some(Arc::new(NoopObjData)),
                Some((ZwlrScreencopyManagerV1::interface(), sc_ver)),
            )
            .expect("bind screencopy manager");

        // 3. With empty `capture_dmabuf_formats()`, `capture_output(HDMI-A-1)` advertises
        //    HDMI-A-1's 1920x1080 dimensions (NOT primary 1280x720!) and zero linux_dmabuf events.
        let full_log = Arc::new(Mutex::new(FrameLog::default()));
        let _full_frame = backend
            .send_request(
                Message {
                    sender_id: mgr_id.clone(),
                    opcode: 0, // capture_output
                    args: [
                        Argument::NewId(ClientObjectId::null()),
                        Argument::Int(0),
                        Argument::Object(hdmi_out.id()),
                    ]
                    .into_iter()
                    .collect(),
                },
                Some(Arc::new(FrameObjData(Arc::clone(&full_log)))),
                Some((ZwlrScreencopyFrameV1::interface(), sc_ver)),
            )
            .expect("capture_output HDMI-A-1");
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        {
            let log = full_log.lock().expect("lock full_log");
            assert_eq!(log.shm_buffer, Some((1920, 1080, 1920 * 4)));
            assert!(log.dmabuf_events.is_empty());
            assert!(log.buffer_done);
            assert!(!log.failed);
        }

        // 4. With GPU DMA-BUF capture formats populated, v3 advertises ARGB8888 + XRGB8888
        //    `linux_dmabuf` events before `buffer_done`, and `wl_shm` copy succeeds on HDMI-A-1!
        state.set_capture_dmabuf_formats(vec![
            CaptureDmabufFormat {
                fourcc: DRM_FORMAT_ARGB8888,
                modifiers: vec![DRM_FORMAT_MOD_LINEAR],
            },
            CaptureDmabufFormat {
                fourcc: DRM_FORMAT_XRGB8888,
                modifiers: vec![DRM_FORMAT_MOD_LINEAR],
            },
            CaptureDmabufFormat {
                fourcc: DRM_FORMAT_ABGR8888,
                modifiers: vec![DRM_FORMAT_MOD_LINEAR],
            },
        ]);
        let reg_log = Arc::new(Mutex::new(FrameLog::default()));
        let reg_frame = backend
            .send_request(
                Message {
                    sender_id: mgr_id.clone(),
                    opcode: 1, // capture_output_region
                    args: [
                        Argument::NewId(ClientObjectId::null()),
                        Argument::Int(0),
                        Argument::Object(hdmi_out.id()),
                        Argument::Int(1400), // valid on HDMI-A-1 (1920px wide), out-of-bounds on 1280px primary!
                        Argument::Int(100),
                        Argument::Int(64),
                        Argument::Int(48),
                    ]
                    .into_iter()
                    .collect(),
                },
                Some(Arc::new(FrameObjData(Arc::clone(&reg_log)))),
                Some((ZwlrScreencopyFrameV1::interface(), sc_ver)),
            )
            .expect("capture_output_region HDMI-A-1");
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        {
            let log = reg_log.lock().expect("lock reg_log");
            assert_eq!(log.shm_buffer, Some((64, 48, 64 * 4)));
            assert_eq!(
                log.dmabuf_events,
                vec![(DRM_FORMAT_ARGB8888, 64, 48), (DRM_FORMAT_XRGB8888, 64, 48),]
            );
            assert!(log.buffer_done);
            assert!(!log.failed);
        }

        // Supply a wl_shm buffer and verify fulfillment delivers monotonic Ready + pixels.
        let shm = client.shm.as_ref().expect("wl_shm").clone();
        let buf_len = (64 * 48 * 4) as usize;
        let mut shm_file = tempfile::tempfile().expect("shm file");
        shm_file.write_all(&vec![0_u8; buf_len]).expect("zero shm");
        shm_file.flush().expect("flush shm");
        let pool = shm.create_pool(shm_file.as_fd(), buf_len as i32, &qh, ());
        let shm_buf = pool.create_buffer(0, 64, 48, 64 * 4, c_wl_shm::Format::Argb8888, &qh, ());
        let _ = backend
            .send_request(
                Message {
                    sender_id: reg_frame,
                    opcode: 0, // copy
                    args: [Argument::Object(shm_buf.id())].into_iter().collect(),
                },
                None,
                None,
            )
            .expect("send copy");
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        state.process_headless_captures();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        {
            let log = reg_log.lock().expect("lock reg_log after copy");
            assert!(log.ready_ts.is_some(), "expected Ready event");
            assert!(!log.failed);
        }
        shm_file.seek(SeekFrom::Start(0)).expect("seek shm");
        let mut out_px = vec![0_u8; buf_len];
        shm_file.read_exact(&mut out_px).expect("read shm");
        assert_eq!(out_px[3], 255, "captured ARGB8888 pixel must be opaque");

        // 5. Out-of-bounds region fails immediately.
        let oob_log = Arc::new(Mutex::new(FrameLog::default()));
        let _oob_frame = backend
            .send_request(
                Message {
                    sender_id: mgr_id.clone(),
                    opcode: 1,
                    args: [
                        Argument::NewId(ClientObjectId::null()),
                        Argument::Int(0),
                        Argument::Object(hdmi_out.id()),
                        Argument::Int(1900),
                        Argument::Int(0),
                        Argument::Int(64),
                        Argument::Int(48),
                    ]
                    .into_iter()
                    .collect(),
                },
                Some(Arc::new(FrameObjData(Arc::clone(&oob_log)))),
                Some((ZwlrScreencopyFrameV1::interface(), sc_ver)),
            )
            .expect("capture_output_region OOB");
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            oob_log.lock().expect("oob").failed,
            "out-of-bounds region must emit failed() immediately"
        );

        // 6. Client submitting a DMA-BUF wl_buffer in headless mode (no GPU) cleanly receives
        //    `failed()` rather than panicking or misrouting into `wl_shm`.
        let dmabuf_log = Arc::new(Mutex::new(FrameLog::default()));
        let dmabuf_frame = backend
            .send_request(
                Message {
                    sender_id: mgr_id.clone(),
                    opcode: 1,
                    args: [
                        Argument::NewId(ClientObjectId::null()),
                        Argument::Int(0),
                        Argument::Object(hdmi_out.id()),
                        Argument::Int(0),
                        Argument::Int(0),
                        Argument::Int(32),
                        Argument::Int(24),
                    ]
                    .into_iter()
                    .collect(),
                },
                Some(Arc::new(FrameObjData(Arc::clone(&dmabuf_log)))),
                Some((ZwlrScreencopyFrameV1::interface(), sc_ver)),
            )
            .expect("capture_output_region for dmabuf rejection");
        let dmabuf_mgr = client.dmabuf.as_ref().expect("zwp_linux_dmabuf_v1").clone();
        let params = dmabuf_mgr.create_params(&qh, ());
        let dummy_fd = tempfile::tempfile().expect("dummy dmabuf file");
        dummy_fd
            .set_len(32 * 4 * 24)
            .expect("size dummy dmabuf file");
        params.add(dummy_fd.as_fd(), 0, 0, 32 * 4, 0, 0);
        let dmabuf_wl_buf = params.create_immed(
            32,
            24,
            DRM_FORMAT_ARGB8888,
            zwp_linux_buffer_params_v1::Flags::empty(),
            &qh,
            (),
        );
        let _ = backend
            .send_request(
                Message {
                    sender_id: dmabuf_frame,
                    opcode: 0,
                    args: [Argument::Object(dmabuf_wl_buf.id())].into_iter().collect(),
                },
                None,
                None,
            )
            .expect("send copy with dmabuf");
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        state.process_headless_captures();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            dmabuf_log.lock().expect("dmabuf_log").failed,
            "DMA-BUF screencopy without GPU context must fail cleanly"
        );

        // 7. Disconnecting/removing HDMI-A-1 causes subsequent capture_output on stale wl_output
        //    to emit `failed()` immediately!
        assert!(state.remove_output(hdmi_id).is_some());
        let dead_log = Arc::new(Mutex::new(FrameLog::default()));
        let _dead_frame = backend
            .send_request(
                Message {
                    sender_id: mgr_id,
                    opcode: 0,
                    args: [
                        Argument::NewId(ClientObjectId::null()),
                        Argument::Int(0),
                        Argument::Object(hdmi_out.id()),
                    ]
                    .into_iter()
                    .collect(),
                },
                Some(Arc::new(FrameObjData(Arc::clone(&dead_log)))),
                Some((ZwlrScreencopyFrameV1::interface(), sc_ver)),
            )
            .expect("capture_output on removed output");
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert!(
            dead_log.lock().expect("dead_log").failed,
            "capture_output on removed/inactive wl_output must emit failed() immediately"
        );
    }

    #[test]
    fn screenshot_to_clipboard_publishes_exact_png_over_ext_data_control_and_honest_status() {
        use std::{
            io::Read,
            os::{fd::AsFd, unix::net::UnixStream},
        };

        use kylver_core::Action;
        use smithay::reexports::{
            rustix::pipe::{PipeFlags, pipe_with},
            wayland_server::Display,
        };
        use wayland_client::{
            Connection, Dispatch as ClientDispatch, QueueHandle,
            protocol::{wl_registry, wl_seat},
        };
        use wayland_protocols::ext::data_control::v1::client::{
            ext_data_control_device_v1, ext_data_control_manager_v1, ext_data_control_offer_v1,
        };

        use crate::{data_control::MAX_PERSISTED_MIME_BYTES, state::ClientState};

        #[derive(Default)]
        struct WatcherState {
            seat: Option<wl_seat::WlSeat>,
            manager: Option<ext_data_control_manager_v1::ExtDataControlManagerV1>,
            device: Option<ext_data_control_device_v1::ExtDataControlDeviceV1>,
            offer_mimes: HashMap<wayland_client::backend::ObjectId, Vec<String>>,
            current_offer: Option<ext_data_control_offer_v1::ExtDataControlOfferV1>,
        }
        impl ClientDispatch<wl_registry::WlRegistry, ()> for WatcherState {
            fn event(
                s: &mut Self,
                reg: &wl_registry::WlRegistry,
                ev: wl_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    match interface.as_str() {
                        "wl_seat" => s.seat = Some(reg.bind(name, version.min(5), qh, ())),
                        "ext_data_control_manager_v1" => {
                            s.manager = Some(reg.bind(name, version.min(1), qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl ClientDispatch<wl_seat::WlSeat, ()> for WatcherState {
            fn event(
                _: &mut Self,
                _: &wl_seat::WlSeat,
                _: wl_seat::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl ClientDispatch<ext_data_control_manager_v1::ExtDataControlManagerV1, ()> for WatcherState {
            fn event(
                _: &mut Self,
                _: &ext_data_control_manager_v1::ExtDataControlManagerV1,
                _: ext_data_control_manager_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl ClientDispatch<ext_data_control_device_v1::ExtDataControlDeviceV1, ()> for WatcherState {
            fn event(
                s: &mut Self,
                _: &ext_data_control_device_v1::ExtDataControlDeviceV1,
                ev: ext_data_control_device_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match ev {
                    ext_data_control_device_v1::Event::DataOffer { id } => {
                        s.offer_mimes
                            .insert(wayland_client::Proxy::id(&id), Vec::new());
                    }
                    ext_data_control_device_v1::Event::Selection { id } => {
                        s.current_offer = id;
                    }
                    _ => {}
                }
            }
            wayland_client::event_created_child!(WatcherState, ext_data_control_device_v1::ExtDataControlDeviceV1, [
                ext_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (ext_data_control_offer_v1::ExtDataControlOfferV1, ()),
            ]);
        }
        impl ClientDispatch<ext_data_control_offer_v1::ExtDataControlOfferV1, ()> for WatcherState {
            fn event(
                s: &mut Self,
                proxy: &ext_data_control_offer_v1::ExtDataControlOfferV1,
                ev: ext_data_control_offer_v1::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let ext_data_control_offer_v1::Event::Offer { mime_type } = ev {
                    s.offer_mimes
                        .entry(wayland_client::Proxy::id(proxy))
                        .or_default()
                        .push(mime_type);
                }
            }
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let shot_path = dir.path().join("native-clip.png");
        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "wayland-clip-shot".to_owned(),
            CoreSize::new(640, 480),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        state.headless_mode = true;

        let (srv_sock, cli_sock) = UnixStream::pair().expect("watcher pair");
        let _cli = display
            .handle()
            .insert_client(srv_sock, Arc::new(ClientState::default()))
            .expect("insert watcher");
        let conn = Connection::from_socket(cli_sock).expect("conn");
        let mut queue = conn.new_event_queue::<WatcherState>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let mut watcher = WatcherState::default();

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut wayland_client::EventQueue<WatcherState>,
                    watcher: &mut WatcherState| {
            for _ in 0..8 {
                conn.flush().expect("flush");
                display.dispatch_clients(state).expect("srv dispatch");
                display.flush_clients().expect("srv flush");
                if let Some(g) = conn.prepare_read() {
                    let _ = g.read();
                }
                queue.dispatch_pending(watcher).expect("cli dispatch");
            }
        };

        pump(&mut display, &mut state, &conn, &mut queue, &mut watcher);
        watcher.device = Some(
            watcher
                .manager
                .as_ref()
                .expect("ext_data_control_manager_v1")
                .get_data_device(watcher.seat.as_ref().expect("wl_seat"), &qh, ()),
        );
        pump(&mut display, &mut state, &conn, &mut queue, &mut watcher);

        // 1. Capture screenshot with `copy_to_clipboard: true` -> publishes directly without wl-copy!
        let _ = state
            .execute_capture_action(CaptureAction::Screenshot {
                target: CaptureTarget::Region {
                    x: 8,
                    y: 12,
                    width: 48,
                    height: 32,
                },
                include_cursor: false,
                copy_to_clipboard: true,
                save_path: Some(shot_path.to_string_lossy().into_owned()),
            })
            .expect("queue screenshot");
        state.process_headless_captures();

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut saved_event = None;
        while Instant::now() < deadline {
            let events = state.drain_capture_completions();
            if let Some(ev) = events.into_iter().next() {
                saved_event = Some(ev);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            matches!(
                saved_event,
                Some(CaptureEventPayload::ScreenshotSaved {
                    width: 48,
                    height: 32,
                    copied_to_clipboard: true,
                    ..
                })
            ),
            "expected ScreenshotSaved with copied_to_clipboard == true, got {saved_event:?}"
        );

        // 2. Verify ext-data-control-v1 watcher received exact PNG bytes matching the saved file!
        pump(&mut display, &mut state, &conn, &mut queue, &mut watcher);
        let offer = watcher
            .current_offer
            .clone()
            .expect("watcher must receive compositor-published PNG selection offer");
        let offered_mimes = watcher
            .offer_mimes
            .get(&wayland_client::Proxy::id(&offer))
            .cloned()
            .unwrap_or_default();
        assert_eq!(offered_mimes, vec!["image/png".to_owned()]);

        let (read_fd, write_fd) = pipe_with(PipeFlags::CLOEXEC).expect("pipe");
        offer.receive("image/png".to_owned(), write_fd.as_fd());
        drop(write_fd);
        pump(&mut display, &mut state, &conn, &mut queue, &mut watcher);

        let mut pasted_png = Vec::new();
        std::fs::File::from(read_fd)
            .read_to_end(&mut pasted_png)
            .expect("read pasted PNG");
        let disk_png = fs::read(&shot_path).expect("read saved PNG file");
        assert_eq!(
            pasted_png, disk_png,
            "ext-data-control-v1 clipboard bytes must match saved PNG byte-for-byte"
        );

        // 3. Honest reporting: locked session MUST report `copied_to_clipboard == false`.
        state.dispatch(Action::LockSession);
        assert!(state.core.is_locked());
        let _ = state
            .capture
            .async_tx
            .send(AsyncCaptureCompletion::ScreenshotSaved {
                path: shot_path.to_string_lossy().into_owned(),
                width: 48,
                height: 32,
                png_bytes: Some(disk_png),
            });
        let locked_events = state.drain_capture_completions();
        assert!(matches!(
            locked_events.as_slice(),
            [CaptureEventPayload::ScreenshotSaved {
                copied_to_clipboard: false,
                ..
            }]
        ));

        // 4. Honest reporting: oversized PNG (> 8 MiB) MUST report `copied_to_clipboard == false`.
        state.dispatch(Action::SessionUnlocked);
        assert!(!state.core.is_locked());
        let _ = state
            .capture
            .async_tx
            .send(AsyncCaptureCompletion::ScreenshotSaved {
                path: shot_path.to_string_lossy().into_owned(),
                width: 48,
                height: 32,
                png_bytes: Some(vec![0x89; MAX_PERSISTED_MIME_BYTES + 1]),
            });
        let oversized_events = state.drain_capture_completions();
        assert!(matches!(
            oversized_events.as_slice(),
            [CaptureEventPayload::ScreenshotSaved {
                copied_to_clipboard: false,
                ..
            }]
        ));
    }

    #[test]
    fn zwlr_screencopy_duplicate_copy_posts_already_used_protocol_error() {
        use std::os::{fd::AsFd, unix::net::UnixStream};

        use smithay::reexports::wayland_server::{Display, Resource as _};
        use wayland_client::{
            Connection, Dispatch as ClientDispatch, Proxy, QueueHandle,
            backend::{
                Backend, ObjectData, ObjectId as ClientObjectId,
                protocol::{Argument, Message},
            },
            protocol::{
                wl_buffer as c_wl_buffer, wl_output as c_wl_output, wl_registry,
                wl_shm as c_wl_shm, wl_shm_pool as c_wl_shm_pool,
            },
        };

        use crate::state::ClientState;

        struct NoopObjData;
        impl ObjectData for NoopObjData {
            fn event(
                self: Arc<Self>,
                _: &Backend,
                _: Message<ClientObjectId, std::os::fd::OwnedFd>,
            ) -> Option<Arc<dyn ObjectData>> {
                None
            }
            fn destroyed(&self, _: ClientObjectId) {}
        }

        #[derive(Default)]
        struct Probe {
            shm: Option<c_wl_shm::WlShm>,
            output: Option<c_wl_output::WlOutput>,
            sc_global: Option<(u32, u32)>,
        }
        impl ClientDispatch<wl_registry::WlRegistry, ()> for Probe {
            fn event(
                s: &mut Self,
                reg: &wl_registry::WlRegistry,
                ev: wl_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    match interface.as_str() {
                        "wl_shm" => s.shm = Some(reg.bind(name, version.min(1), qh, ())),
                        "wl_output" if s.output.is_none() => {
                            s.output = Some(reg.bind(name, version.min(4), qh, ()));
                        }
                        "zwlr_screencopy_manager_v1" => s.sc_global = Some((name, version.min(3))),
                        _ => {}
                    }
                }
            }
        }
        impl ClientDispatch<c_wl_shm::WlShm, ()> for Probe {
            fn event(
                _: &mut Self,
                _: &c_wl_shm::WlShm,
                _: c_wl_shm::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl ClientDispatch<c_wl_shm_pool::WlShmPool, ()> for Probe {
            fn event(
                _: &mut Self,
                _: &c_wl_shm_pool::WlShmPool,
                _: c_wl_shm_pool::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl ClientDispatch<c_wl_buffer::WlBuffer, ()> for Probe {
            fn event(
                _: &mut Self,
                _: &c_wl_buffer::WlBuffer,
                _: c_wl_buffer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl ClientDispatch<c_wl_output::WlOutput, ()> for Probe {
            fn event(
                _: &mut Self,
                _: &c_wl_output::WlOutput,
                _: c_wl_output::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "wayland-sc-already-used".to_owned(),
            CoreSize::new(640, 480),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        state.headless_mode = true;

        let (srv_sock, cli_sock) = UnixStream::pair().expect("pair");
        let _cli = display
            .handle()
            .insert_client(srv_sock, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(cli_sock).expect("conn");
        let mut queue = conn.new_event_queue::<Probe>();
        let qh = queue.handle();
        let reg = conn.display().get_registry(&qh, ());
        let mut probe = Probe::default();

        for _ in 0..8 {
            let _ = conn.flush();
            display.dispatch_clients(&mut state).expect("srv dispatch");
            display.flush_clients().expect("srv flush");
            if let Some(g) = conn.prepare_read() {
                let _ = g.read();
            }
            queue.dispatch_pending(&mut probe).expect("cli dispatch");
        }

        let (sc_name, sc_ver) = probe.sc_global.expect("screencopy global");
        let out = probe.output.as_ref().expect("wl_output").clone();
        let shm = probe.shm.as_ref().expect("wl_shm").clone();
        let backend = conn.backend();

        let mgr_id = backend
            .send_request(
                Message {
                    sender_id: reg.id(),
                    opcode: 0,
                    args: [
                        Argument::Uint(sc_name),
                        Argument::Str(Some(Box::new(
                            std::ffi::CString::new("zwlr_screencopy_manager_v1").expect("cstr"),
                        ))),
                        Argument::Uint(sc_ver),
                        Argument::NewId(ClientObjectId::null()),
                    ]
                    .into_iter()
                    .collect(),
                },
                Some(Arc::new(NoopObjData)),
                Some((ZwlrScreencopyManagerV1::interface(), sc_ver)),
            )
            .expect("bind manager");

        let frame_id = backend
            .send_request(
                Message {
                    sender_id: mgr_id,
                    opcode: 1, // capture_output_region
                    args: [
                        Argument::NewId(ClientObjectId::null()),
                        Argument::Int(0),
                        Argument::Object(out.id()),
                        Argument::Int(0),
                        Argument::Int(0),
                        Argument::Int(32),
                        Argument::Int(24),
                    ]
                    .into_iter()
                    .collect(),
                },
                Some(Arc::new(NoopObjData)),
                Some((ZwlrScreencopyFrameV1::interface(), sc_ver)),
            )
            .expect("capture_output_region");

        let buf_len = (32 * 24 * 4) as usize;
        let mut shm_file = tempfile::tempfile().expect("shm file");
        shm_file.write_all(&vec![0_u8; buf_len]).expect("zero shm");
        let pool = shm.create_pool(shm_file.as_fd(), buf_len as i32, &qh, ());
        let buf = pool.create_buffer(0, 32, 24, 32 * 4, c_wl_shm::Format::Argb8888, &qh, ());

        // Send two Copy requests on the same frame before capture fulfillment.
        for opcode in [0_u16, 2_u16] {
            let _ = backend
                .send_request(
                    Message {
                        sender_id: frame_id.clone(),
                        opcode, // 0 = copy, 2 = copy_with_damage
                        args: [Argument::Object(buf.id())].into_iter().collect(),
                    },
                    None,
                    None,
                )
                .expect("send copy");
        }

        for _ in 0..8 {
            let _ = conn.flush();
            let _ = display.dispatch_clients(&mut state);
            let _ = display.flush_clients();
            if let Some(g) = conn.prepare_read() {
                let _ = g.read();
            }
            let _ = queue.dispatch_pending(&mut probe);
        }

        let proto_err = conn
            .protocol_error()
            .expect("duplicate copy must trigger zwlr_screencopy_frame_v1 AlreadyUsed error");
        assert_eq!(
            proto_err.code,
            zwlr_screencopy_frame_v1::Error::AlreadyUsed as u32
        );
        assert_eq!(proto_err.object_interface, "zwlr_screencopy_frame_v1");
    }

    #[test]
    fn screencopy_dmabuf_flags_rejects_y_invert() {
        use std::os::fd::OwnedFd;

        use smithay::backend::allocator::{
            Fourcc, Modifier,
            dmabuf::{Dmabuf, DmabufFlags},
        };

        let make_dmabuf = |flags: DmabufFlags| {
            let file = tempfile::tempfile().expect("temp dmabuf fd");
            file.set_len(32 * 4 * 24).expect("size temp dmabuf");
            let mut builder = Dmabuf::builder((32, 24), Fourcc::Argb8888, Modifier::Linear, flags);
            assert!(builder.add_plane(OwnedFd::from(file), 0, 0, 32 * 4));
            builder.build().expect("build dmabuf")
        };

        let normal = make_dmabuf(DmabufFlags::empty());
        assert!(screencopy_dmabuf_flags_supported(&normal));

        let inverted = make_dmabuf(DmabufFlags::Y_INVERT);
        assert!(!screencopy_dmabuf_flags_supported(&inverted));
    }

    #[test]
    fn zwlr_screencopy_fails_in_flight_frame_when_target_output_enters_mirror_mode() {
        use std::{
            io::Write,
            os::{fd::AsFd, unix::net::UnixStream},
            sync::{Arc, Mutex},
        };

        use kylver_core::Size;
        use kylver_protocol::ipc::OutputSummary;
        use smithay::reexports::{
            wayland_protocols_wlr::screencopy::v1::server::{
                zwlr_screencopy_frame_v1::ZwlrScreencopyFrameV1,
                zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
            },
            wayland_server::{Display, Resource},
        };
        use wayland_client::{
            Connection, Dispatch as ClientDispatch, Proxy, QueueHandle,
            backend::{
                Backend, ObjectData, ObjectId as ClientObjectId,
                protocol::{Argument, Message},
            },
            protocol::{
                wl_buffer as c_wl_buffer, wl_output as c_wl_output, wl_registry,
                wl_shm as c_wl_shm, wl_shm_pool as c_wl_shm_pool,
            },
        };

        use crate::state::ClientState;

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-screencopy-mirror-test".to_owned(),
            Size::new(128, 96),
            false,
            None,
            None,
            None,
        )
        .expect("init state");
        let primary_name = state
            .primary_output()
            .expect("primary output")
            .info
            .name
            .clone();
        let hdmi_id = state.add_output(OutputSummary {
            name: "HDMI-A-1".to_owned(),
            x: 128,
            y: 0,
            width: 128,
            height: 96,
            refresh_mhz: 60_000,
            scale_120: 120,
            enabled: true,
            ..OutputSummary::default()
        });

        #[derive(Default)]
        struct FrameLog {
            ready: bool,
            failed: bool,
        }
        struct FrameObjData(Arc<Mutex<FrameLog>>);
        impl ObjectData for FrameObjData {
            fn event(
                self: Arc<Self>,
                _backend: &Backend,
                msg: Message<ClientObjectId, std::os::fd::OwnedFd>,
            ) -> Option<Arc<dyn ObjectData>> {
                let mut log = self.0.lock().expect("lock frame log");
                match msg.opcode {
                    2 => log.ready = true,
                    3 => log.failed = true,
                    _ => {}
                }
                None
            }
            fn destroyed(&self, _object_id: ClientObjectId) {}
        }
        struct NoopObjData;
        impl ObjectData for NoopObjData {
            fn event(
                self: Arc<Self>,
                _backend: &Backend,
                _msg: Message<ClientObjectId, std::os::fd::OwnedFd>,
            ) -> Option<Arc<dyn ObjectData>> {
                None
            }
            fn destroyed(&self, _object_id: ClientObjectId) {}
        }

        #[derive(Default)]
        struct MirrorScClient {
            shm: Option<c_wl_shm::WlShm>,
            sc_global: Option<(u32, u32)>,
            outputs: Vec<(c_wl_output::WlOutput, Option<String>)>,
        }
        impl ClientDispatch<wl_registry::WlRegistry, ()> for MirrorScClient {
            fn event(
                s: &mut Self,
                reg: &wl_registry::WlRegistry,
                ev: wl_registry::Event,
                _: &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    match interface.as_str() {
                        "wl_shm" => s.shm = Some(reg.bind(name, version.min(1), qh, ())),
                        "zwlr_screencopy_manager_v1" => s.sc_global = Some((name, version.min(3))),
                        "wl_output" => {
                            let idx = s.outputs.len();
                            let out = reg.bind(name, version.min(4), qh, idx);
                            s.outputs.push((out, None));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl ClientDispatch<c_wl_shm::WlShm, ()> for MirrorScClient {
            fn event(
                _: &mut Self,
                _: &c_wl_shm::WlShm,
                _: c_wl_shm::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl ClientDispatch<c_wl_shm_pool::WlShmPool, ()> for MirrorScClient {
            fn event(
                _: &mut Self,
                _: &c_wl_shm_pool::WlShmPool,
                _: c_wl_shm_pool::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl ClientDispatch<c_wl_buffer::WlBuffer, ()> for MirrorScClient {
            fn event(
                _: &mut Self,
                _: &c_wl_buffer::WlBuffer,
                _: c_wl_buffer::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl ClientDispatch<c_wl_output::WlOutput, usize> for MirrorScClient {
            fn event(
                s: &mut Self,
                _: &c_wl_output::WlOutput,
                ev: c_wl_output::Event,
                idx: &usize,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let c_wl_output::Event::Name { name } = ev
                    && let Some(slot) = s.outputs.get_mut(*idx)
                {
                    slot.1 = Some(name);
                }
            }
        }

        let (srv_sock, cli_sock) = UnixStream::pair().expect("pair");
        let _handle = display
            .handle()
            .insert_client(srv_sock, Arc::new(ClientState::default()))
            .expect("insert client");
        let conn = Connection::from_socket(cli_sock).expect("conn");
        let mut queue = conn.new_event_queue::<MirrorScClient>();
        let qh = queue.handle();
        let reg = conn.display().get_registry(&qh, ());
        let mut probe = MirrorScClient::default();

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut wayland_client::EventQueue<MirrorScClient>,
                    probe: &mut MirrorScClient| {
            for _ in 0..6 {
                conn.flush().expect("flush");
                display.dispatch_clients(state).expect("srv dispatch");
                display.flush_clients().expect("srv flush");
                if let Some(g) = conn.prepare_read() {
                    let _ = g.read();
                }
                queue.dispatch_pending(probe).expect("cli dispatch");
            }
        };
        pump(&mut display, &mut state, &conn, &mut queue, &mut probe);

        let (sc_name, sc_ver) = probe.sc_global.expect("screencopy global");
        let shm = probe.shm.clone().expect("wl_shm");
        let hdmi_out = probe
            .outputs
            .iter()
            .find_map(|(o, name)| (name.as_deref() == Some("HDMI-A-1")).then(|| o.clone()))
            .expect("HDMI-A-1 wl_output");

        let backend = conn.backend();
        let mgr_id = backend
            .send_request(
                Message {
                    sender_id: reg.id(),
                    opcode: 0,
                    args: [
                        Argument::Uint(sc_name),
                        Argument::Str(Some(Box::new(
                            std::ffi::CString::new("zwlr_screencopy_manager_v1").expect("cstr"),
                        ))),
                        Argument::Uint(sc_ver),
                        Argument::NewId(ClientObjectId::null()),
                    ]
                    .into_iter()
                    .collect(),
                },
                Some(Arc::new(NoopObjData)),
                Some((ZwlrScreencopyManagerV1::interface(), sc_ver)),
            )
            .expect("bind manager");

        // Queue an in-flight `copy` on independent HDMI-A-1 before it enters mirror mode.
        let in_flight_log = Arc::new(Mutex::new(FrameLog::default()));
        let frame_id = backend
            .send_request(
                Message {
                    sender_id: mgr_id.clone(),
                    opcode: 0, // capture_output
                    args: [
                        Argument::NewId(ClientObjectId::null()),
                        Argument::Int(0),
                        Argument::Object(hdmi_out.id()),
                    ]
                    .into_iter()
                    .collect(),
                },
                Some(Arc::new(FrameObjData(Arc::clone(&in_flight_log)))),
                Some((ZwlrScreencopyFrameV1::interface(), sc_ver)),
            )
            .expect("capture_output");

        let buf_len = (128 * 96 * 4) as usize;
        let mut shm_file = tempfile::tempfile().expect("shm file");
        shm_file.write_all(&vec![0_u8; buf_len]).expect("zero shm");
        let pool = shm.create_pool(shm_file.as_fd(), buf_len as i32, &qh, ());
        let buf = pool.create_buffer(0, 128, 96, 128 * 4, c_wl_shm::Format::Argb8888, &qh, ());

        let _ = backend
            .send_request(
                Message {
                    sender_id: frame_id,
                    opcode: 0, // copy
                    args: [Argument::Object(buf.id())].into_iter().collect(),
                },
                None,
                None,
            )
            .expect("send copy");
        pump(&mut display, &mut state, &conn, &mut queue, &mut probe);

        // Transition HDMI-A-1 into mirror mode before capture fulfillment runs.
        let mut mirrored_hdmi = state.outputs.get(hdmi_id).expect("HDMI-A-1").info.clone();
        mirrored_hdmi.mirror_of = Some(primary_name);
        state
            .reconfigure_output(hdmi_id, mirrored_hdmi)
            .expect("mirror HDMI-A-1");

        state.process_headless_captures();
        pump(&mut display, &mut state, &conn, &mut queue, &mut probe);

        {
            let log = in_flight_log.lock().expect("lock in_flight_log");
            assert!(
                log.failed && !log.ready,
                "in-flight zwlr_screencopy frame must fail once target output enters mirror mode"
            );
        }

        // Subsequent capture_output using the stale HDMI-A-1 wl_output proxy must also fail.
        let stale_log = Arc::new(Mutex::new(FrameLog::default()));
        let _stale_frame = backend
            .send_request(
                Message {
                    sender_id: mgr_id,
                    opcode: 0, // capture_output
                    args: [
                        Argument::NewId(ClientObjectId::null()),
                        Argument::Int(0),
                        Argument::Object(hdmi_out.id()),
                    ]
                    .into_iter()
                    .collect(),
                },
                Some(Arc::new(FrameObjData(Arc::clone(&stale_log)))),
                Some((ZwlrScreencopyFrameV1::interface(), sc_ver)),
            )
            .expect("stale capture_output");
        pump(&mut display, &mut state, &conn, &mut queue, &mut probe);

        let log2 = stale_log.lock().expect("lock stale_log");
        assert!(
            log2.failed && !log2.ready,
            "new zwlr_screencopy request against stale mirrored wl_output must fail immediately"
        );
    }
}
