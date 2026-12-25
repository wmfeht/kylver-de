// SPDX-License-Identifier: MIT

//! Capture scheduling queries and status snapshots.

use super::CaptureManager;
use kylver_core::{OutputId, WindowId};
use kylver_protocol::ipc::{CaptureAudioMode, CaptureStatusSnapshot, CaptureTarget};
use std::{
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

impl CaptureManager {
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
            || !self.pending_live_captures.is_empty()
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

    #[must_use]
    pub fn has_output_reusing_work_due(&self, output_id: OutputId, is_primary: bool) -> bool {
        if self.has_pending_screencopy_for_output(output_id) {
            return true;
        }
        let rec_reuses = self.active_recording.as_ref().is_some_and(|rec| {
            rec.only_window.is_none()
                && rec.target_output_id == output_id
                && Instant::now() >= rec.next_frame_at
        });
        if rec_reuses {
            return true;
        }
        if !is_primary {
            return false;
        }
        self.has_pending_freeze()
            || self.frozen_release_requested
            || self
                .pending_screenshots
                .iter()
                .any(|req| req.only_window.is_none())
    }

    /// Returns `true` if the active screen recording is due to capture a frame right now.
    #[must_use]
    pub fn recording_frame_due(&self) -> bool {
        self.active_recording
            .as_ref()
            .is_some_and(|rec| Instant::now() >= rec.next_frame_at)
    }

    /// Identifies the scheduled frame even after its deadline has passed. A successful
    /// late readback advances this value; a full readback queue leaves it unchanged.
    pub(crate) fn recording_deadline(&self) -> Option<(u64, Instant)> {
        self.active_recording
            .as_ref()
            .map(|rec| (rec.session_id, rec.next_frame_at))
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
}
