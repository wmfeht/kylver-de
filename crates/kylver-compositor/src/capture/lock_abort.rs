// SPDX-License-Identifier: MIT

//! Cancel queued and active captures on session lock.

use super::{CaptureActionOutcome, CaptureManager, ScreencopyFrameSpec};
use kylver_protocol::ipc::CaptureEventPayload;
use smithay::reexports::wayland_server::Resource;

impl CaptureManager {
    /// Immediately aborts all capture activity when the session locks: fails every pending
    /// `zwlr_screencopy_frame_v1`, drops queued screenshots and frozen screenshot frames, and
    /// stops any active screen recording so locked credentials can never be captured or recorded.
    pub fn abort_all_for_session_lock(&mut self) -> Option<CaptureEventPayload> {
        self.clear_freeze_immediately();
        self.pending_screenshots.clear();
        self.fail_pending_live_captures(
            kylver_protocol::automation::ErrorCode::SessionLocked,
            "session is locked",
        );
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

        if self.is_recording()
            && let Ok(CaptureActionOutcome::Ok { event, .. }) = self.stop_recording()
        {
            return event;
        }
        None
    }
}
