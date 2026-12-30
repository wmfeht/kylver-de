// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use kylver_core::{OutputId, WindowId};
use kylver_protocol::ipc::{CaptureAudioMode, CaptureStatusSnapshot, CaptureTarget};

use super::CaptureManager;

impl CaptureManager {
    #[must_use]
    pub fn is_recording(&self) -> bool {
        self.active_recording.is_some()
    }

    #[must_use]
    pub fn is_recording_output(&self, output_id: OutputId, _is_primary: bool) -> bool {
        self.active_recording
            .as_ref()
            .is_some_and(|rec| rec.target_output_id == output_id)
    }

    #[must_use]
    pub fn is_recording_window(&self, window_id: WindowId) -> bool {
        self.active_recording.as_ref().is_some_and(|rec| {
            rec.only_window == Some(window_id)
                || matches!(rec.target, CaptureTarget::Window { id } if id == window_id.0)
        })
    }

    #[must_use]
    pub fn active_recording_window(&self) -> Option<WindowId> {
        self.active_recording
            .as_ref()
            .and_then(|rec| rec.only_window)
    }

    #[must_use]
    pub fn has_pending_recording_attach(&self) -> bool {
        self.active_recording
            .as_ref()
            .is_some_and(|rec| rec.pending_attach_format.is_some())
    }

    #[must_use]
    pub fn has_recording_due_for_output(&self, output_id: OutputId) -> bool {
        self.active_recording.as_ref().is_some_and(|rec| {
            rec.target_output_id == output_id
                && rec.is_ready_to_submit()
                && Instant::now() >= rec.next_frame_at
        })
    }

    #[must_use]
    pub fn wants_external_dmabuf_source(&self, output_id: OutputId) -> bool {
        self.active_recording
            .as_ref()
            .is_some_and(|rec| rec.target_output_id == output_id && rec.ring.is_planar())
    }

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

    #[must_use]
    pub fn has_pending_screencopy_for_output(&self, output_id: OutputId) -> bool {
        self.screencopy_frames
            .values()
            .any(|f| f.target_output_id == output_id && f.pending_buffer.is_some())
    }

    #[must_use]
    pub fn has_pending_screenshot_output_reuse(&self) -> bool {
        self.has_pending_freeze()
            || self.frozen_release_requested
            || self
                .pending_screenshots
                .iter()
                .any(|req| req.only_window.is_none())
    }

    #[must_use]
    pub fn has_output_reusing_work_due(&self, output_id: OutputId, is_primary: bool) -> bool {
        if self.has_pending_screencopy_for_output(output_id) {
            return true;
        }
        let rec_reuses = self.active_recording.as_ref().is_some_and(|rec| {
            rec.only_window.is_none()
                && rec.target_output_id == output_id
                && rec.is_ready_to_submit()
                && Instant::now() >= rec.next_frame_at
        });
        if rec_reuses {
            return true;
        }
        is_primary && self.has_pending_screenshot_output_reuse()
    }

    #[must_use]
    pub fn recording_frame_due(&self) -> bool {
        self.active_recording
            .as_ref()
            .is_some_and(|rec| rec.is_ready_to_submit() && Instant::now() >= rec.next_frame_at)
    }

    pub(crate) fn recording_deadline(&self) -> Option<(u64, Instant)> {
        self.active_recording
            .as_ref()
            .filter(|rec| rec.is_ready_to_submit())
            .map(|rec| (rec.session_id, rec.next_frame_at))
    }

    #[must_use]
    pub fn has_work_due(&self) -> bool {
        self.has_pending_one_shot() || self.recording_frame_due()
    }

    #[must_use]
    pub fn next_recording_wait(&self) -> Option<Duration> {
        let rec = self
            .active_recording
            .as_ref()
            .filter(|rec| rec.is_ready_to_submit())?;
        Some(rec.next_frame_at.saturating_duration_since(Instant::now()))
    }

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
                frames_written: rec.frames_written,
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
