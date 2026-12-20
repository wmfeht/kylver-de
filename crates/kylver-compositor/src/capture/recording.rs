// SPDX-License-Identifier: MIT

//! Recording session startup, encoder selection and asynchronous shutdown.

use super::{
    ActiveRecording, AsyncCaptureCompletion, CaptureActionOutcome, CaptureManager,
    paths::recording_path, resolve_target_region,
};
use kylver_core::Size as CoreSize;
use kylver_protocol::ipc::{CaptureAudioMode, CaptureEventPayload, CaptureTarget, WindowSummary};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tracing::info;

pub(super) mod ffmpeg;
mod worker;

pub(super) struct RecordingRequest {
    pub(super) target: CaptureTarget,
    pub(super) include_cursor: bool,
    pub(super) audio: CaptureAudioMode,
    pub(super) fps: u32,
    pub(super) save_path: Option<String>,
}

pub(super) struct CaptureEnvironment<'a> {
    pub(super) output_size: CoreSize,
    pub(super) windows: &'a [WindowSummary],
    pub(super) headless: bool,
}

impl CaptureManager {
    pub(super) fn start_recording(
        &mut self,
        request: RecordingRequest,
        env: CaptureEnvironment<'_>,
    ) -> Result<CaptureActionOutcome, String> {
        if self.active_recording.is_some() {
            return Err("a screen recording is already active".to_owned());
        }
        let (region, only_window) =
            resolve_target_region(request.target, env.output_size, env.windows, true)?;
        let fps = request.fps.clamp(10, 120);

        let path = recording_path(request.save_path)?;
        let width = u32::try_from(region[2].max(2)).unwrap_or(2);
        let height = u32::try_from(region[3].max(2)).unwrap_or(2);
        let want_hdr10 = matches!(
            (self.recording_color_mode, self.recording_output_is_hdr),
            (
                kylver_tokens::hdr::RecordingColorMode::Hdr10
                    | kylver_tokens::hdr::RecordingColorMode::Auto,
                true
            )
        );
        let (is_hdr10, encoder, fallback_notice) = if env.headless {
            (want_hdr10, "headless-mock".to_owned(), None)
        } else if want_hdr10 {
            if let Some(enc) = self.detect_hdr10_encoder() {
                (true, enc, None)
            } else {
                let sdr_enc = self.detect_sdr_encoder();
                let msg = format!(
                    "No 10-bit HDR ffmpeg encoder available; falling back to SDR H.264 ({sdr_enc})"
                );
                tracing::warn!("{msg}");
                (false, sdr_enc, Some(msg))
            }
        } else {
            (false, self.detect_sdr_encoder(), None)
        };
        let target_output_id = self
            .recording_target_output_id
            .unwrap_or(kylver_core::OutputId(1));
        let (display_peak_nits, display_min_nits, max_fall_nits) = self.recording_mastering_nits;

        let frames_written = Arc::new(AtomicU64::new(0));
        let alive = Arc::new(AtomicBool::new(true));
        let (frame_tx, frame_rx) = mpsc::sync_channel::<Vec<u8>>(2);
        let started_at = Instant::now();
        let started_at_unix_ms = now_unix_ms();

        let mut recording = ActiveRecording {
            session_id: self.next_recording_session_id,
            target_output_id,
            target: request.target,
            only_window,
            region,
            width,
            height,
            audio: request.audio,
            fps,
            include_cursor: request.include_cursor,
            is_hdr10,
            display_peak_nits,
            display_min_nits,
            max_fall_nits,
            output_path: path,
            encoder,
            started_at,
            started_at_unix_ms,
            next_frame_at: started_at,
            frame_interval: Duration::from_secs_f64(1.0 / f64::from(fps)),
            frames_written,
            alive,
            frame_tx: Some(frame_tx),
            worker: None,
        };
        recording.launch(env.headless, frame_rx, &self.async_tx)?;
        self.next_recording_session_id = self.next_recording_session_id.wrapping_add(1).max(1);
        let mut outcome = self.active_recording.insert(recording).started_event();
        if let Some(note) = fallback_notice {
            let _ = self
                .async_tx
                .send(AsyncCaptureCompletion::Error { message: note });
            if let CaptureActionOutcome::Ok {
                ref mut message, ..
            } = outcome
            {
                message.push_str(" [SDR H.264 fallback: no 10-bit HDR encoder found]");
            }
        }
        Ok(outcome)
    }

    pub(super) fn stop_recording(&mut self) -> Result<CaptureActionOutcome, String> {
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

    fn detect_sdr_encoder(&mut self) -> String {
        if let Some(ref enc) = self.detected_sdr_encoder {
            return enc.clone();
        }
        let chosen = ffmpeg::probe_ffmpeg_encoder();
        info!(encoder = %chosen, "selected ffmpeg hardware/software H.264 encoder");
        self.detected_sdr_encoder = Some(chosen.clone());
        chosen
    }

    fn detect_hdr10_encoder(&mut self) -> Option<String> {
        if let Some(ref cached) = self.detected_hdr10_encoder {
            return cached.clone();
        }
        let chosen = ffmpeg::probe_ffmpeg_hdr10_encoder();
        if let Some(ref enc) = chosen {
            info!(encoder = %enc, "selected ffmpeg hardware/software 10-bit HDR10 encoder");
        }
        self.detected_hdr10_encoder = Some(chosen.clone());
        chosen
    }
}

impl ActiveRecording {
    fn launch(
        &mut self,
        headless: bool,
        frames: mpsc::Receiver<Vec<u8>>,
        tx: &mpsc::Sender<AsyncCaptureCompletion>,
    ) -> Result<(), String> {
        let child = if headless {
            None
        } else {
            Some(ffmpeg::spawn_ffmpeg_recorder(self)?)
        };
        let worker = worker::RecordingWorker {
            output_path: self.output_path.clone(),
            width: self.width,
            height: self.height,
            started_at: self.started_at,
            frames_written: Arc::clone(&self.frames_written),
            alive: Arc::clone(&self.alive),
            tx_done: tx.clone(),
        };
        self.worker = Some(worker.spawn(child, frames)?);
        Ok(())
    }

    fn started_event(&self) -> CaptureActionOutcome {
        let Self {
            width,
            height,
            fps,
            region,
            audio,
            ..
        } = *self;
        let path_str = self.output_path.to_string_lossy().into_owned();
        let encoder = self.encoder.clone();
        info!(
            path = %path_str,
            ?region,
            fps,
            audio = audio.as_str(),
            encoder = %encoder,
            "started native compositor screen recording"
        );

        CaptureActionOutcome::Ok {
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
        }
    }
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}
