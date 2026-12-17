// SPDX-License-Identifier: MIT

use super::*;

impl KylverState {
    /// Re-evaluates live dimensions for all active `ext_image_copy_capture_session_v1` sessions,
    /// stopping sessions whose target disappeared, emitting updated `buffer_size` + constraint
    /// batches + `done` when a target resized, and failing any incompatible parked frame with
    /// [`FailureReason::BufferConstraints`].
    pub fn sync_image_copy_constraints(&mut self) {
        if self.image_capture.sessions.is_empty() {
            return;
        }
        let session_ids: Vec<ImageCopySessionId> =
            self.image_capture.sessions.keys().copied().collect();
        for session_id in session_ids {
            self.sync_single_session_constraints(session_id);
        }
    }

    fn live_capture_size(&self, geom: &ResolvedTargetGeometry, is_cursor: bool) -> (u32, u32) {
        if is_cursor {
            let spr = resolve_current_cursor_sprite(&self.cursor_status)
                .unwrap_or_else(|| fallback_cursor_sprite(CursorIcon::Default));
            (spr.width.max(1), spr.height.max(1))
        } else {
            (geom.crop.width, geom.crop.height)
        }
    }

    pub(super) fn sync_single_session_constraints(&mut self, session_id: ImageCopySessionId) {
        let Some((target, is_cursor, current_size, stopped, resource_destroyed, resource)) =
            self.image_capture.sessions.get(&session_id).map(|s| {
                (
                    s.target.clone(),
                    s.is_cursor(),
                    s.current_size,
                    s.stopped,
                    s.resource_destroyed,
                    s.resource.clone(),
                )
            })
        else {
            return;
        };
        if stopped {
            return;
        }

        let Some(geom) = resolve_target_geometry(self, &target) else {
            self.image_capture.stop_session(session_id);
            return;
        };
        let new_size = self.live_capture_size(&geom, is_cursor);
        if new_size == current_size {
            return;
        }
        if let Some(session) = self.image_capture.sessions.get_mut(&session_id) {
            session.current_size = new_size;
            session.dirty = true;
        }
        if !resource_destroyed && resource.is_alive() {
            emit_session_constraints(self, &resource, new_size, !is_cursor);
        }
        self.check_parked_buffer(session_id, new_size, !is_cursor);
    }

    fn check_parked_buffer(
        &mut self,
        session_id: ImageCopySessionId,
        new_size: (u32, u32),
        allow_dmabuf: bool,
    ) {
        let Some(id) = self
            .image_capture
            .sessions
            .get(&session_id)
            .and_then(|s| s.live_frame)
        else {
            return;
        };
        let Some(frame) = self.image_capture.frames.get(&id) else {
            return;
        };
        if !frame.pending_capture || frame.completed {
            return;
        }
        if frame
            .attached_buffer
            .as_ref()
            .is_some_and(|buf| validate_frame_buffer(self, buf, new_size, allow_dmabuf).is_ok())
        {
            return;
        }
        if let Some(frame) = self.image_capture.frames.get_mut(&id) {
            frame.fail_pending(FailureReason::BufferConstraints);
        }
    }
}
