// SPDX-License-Identifier: MIT

use super::*;

impl ImageCopySession {
    pub(super) const fn is_active(&self) -> bool {
        !self.stopped && !self.resource_destroyed
    }

    pub(super) const fn tracks_damage(&self) -> bool {
        !self.stopped && (!self.resource_destroyed || self.live_frame.is_some())
    }

    pub(super) const fn is_cursor(&self) -> bool {
        matches!(self.kind, SessionKind::Cursor)
    }

    pub(super) const fn paint_cursors(&self) -> bool {
        matches!(
            self.kind,
            SessionKind::Content {
                paint_cursors: true
            }
        )
    }
}

impl ImageCopySession {
    fn stop(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        if !self.resource_destroyed && self.resource.is_alive() {
            self.resource.stopped();
        }
    }

    fn tracks_content(&self) -> bool {
        self.tracks_damage() && !self.is_cursor()
    }

    pub(super) fn tracks_cursor(&self) -> bool {
        self.tracks_damage() && (self.is_cursor() || self.paint_cursors())
    }
}

impl ImageCopyFrame {
    pub(super) fn fail_pending(&mut self, reason: FailureReason) {
        if !self.pending_capture || self.completed {
            return;
        }
        self.pending_capture = false;
        self.completed = true;
        self.attached_buffer = None;
        if self.resource.is_alive() {
            self.resource.failed(reason);
        }
    }
}

impl Default for ImageCopyCaptureManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ImageCopyCaptureManager {
    /// Creates an empty [`ImageCopyCaptureManager`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_session_id: 1,
            next_frame_id: 1,
            next_cursor_session_id: 1,
            sessions: HashMap::new(),
            frames: HashMap::new(),
            pending_async_shm: VecDeque::new(),
            cursor_sessions: HashMap::new(),
            last_cursor_signature: None,
            last_pointer_location: None,
        }
    }

    /// Returns the count of currently active (non-stopped, non-destroyed)
    /// `ext_image_copy_capture_session_v1` sessions.
    #[must_use]
    pub fn active_session_count(&self) -> usize {
        self.sessions.values().filter(|s| s.is_active()).count()
    }

    /// Returns the count of currently active (non-stopped)
    /// `ext_image_copy_capture_cursor_session_v1` sessions.
    #[must_use]
    pub fn active_cursor_session_count(&self) -> usize {
        self.cursor_sessions.values().filter(|c| !c.stopped).count()
    }

    /// Returns `true` if at least one `ext_image_copy_capture_session_v1` session is active.
    #[must_use]
    pub fn has_active_sessions(&self) -> bool {
        self.sessions.values().any(ImageCopySession::is_active)
    }

    /// Returns `true` if any active content `ext_image_copy_capture_session_v1` session targets
    /// `window_id`.
    #[must_use]
    pub fn is_window_captured(&self, window_id: WindowId) -> bool {
        self.is_window_actively_captured(window_id)
    }

    /// Returns `true` if at least one active (non-stopped, non-destroyed) content capture session
    /// targets a toplevel window (`CaptureSourceTarget::Toplevel`).
    #[must_use]
    pub fn has_active_toplevel_captures(&self) -> bool {
        self.sessions.values().any(|session| {
            session.is_active()
                && !session.is_cursor()
                && matches!(session.target, CaptureSourceTarget::Toplevel(_))
        })
    }

    /// Returns `true` if `window_id` is currently targeted by at least one active (non-stopped,
    /// non-destroyed) content `ext_image_copy_capture_session_v1` session.
    ///
    /// Pointer-cursor-only sessions (`SessionKind::Cursor`) are excluded because they do not
    /// capture the toplevel's surface frames.
    #[must_use]
    pub fn is_window_actively_captured(&self, window_id: WindowId) -> bool {
        self.sessions.values().any(|session| {
            session.is_active()
                && !session.is_cursor()
                && session.target == CaptureSourceTarget::Toplevel(window_id)
        })
    }

    /// Returns `true` if any live or detached-with-in-flight-frame session is tracking damage.
    #[must_use]
    pub fn has_damage_tracking_sessions(&self) -> bool {
        self.sessions.values().any(ImageCopySession::tracks_damage)
    }

    /// Returns `true` if any `ext_image_copy_capture_frame_v1` is currently parked/pending
    /// fulfillment (even if its parent session resource was already destroyed).
    #[must_use]
    pub fn has_in_flight_frames(&self) -> bool {
        !self.pending_async_shm.is_empty()
            || self
                .frames
                .values()
                .any(|frame| frame.pending_capture && !frame.completed)
    }

    #[must_use]
    pub fn has_async_shm_in_flight(&self) -> bool {
        !self.pending_async_shm.is_empty()
    }

    pub fn fail_pending_async_shm_for_gpu_lost(&mut self) {
        for pending in self.pending_async_shm.drain(..) {
            if pending.resource.is_alive() {
                pending.resource.failed(FailureReason::Unknown);
            }
        }
    }

    /// Returns `true` if any pending `ext_image_copy_capture_frame_v1` is ready to be fulfilled
    /// right now (either its target is dirty or it is the first frame on its session).
    #[must_use]
    pub fn has_due_frames(&self) -> bool {
        self.frames.values().any(|frame| {
            if !frame.pending_capture || frame.completed {
                return false;
            }
            self.sessions
                .get(&frame.session_id)
                .is_some_and(|session| session.dirty || !session.has_delivered_frame)
        })
    }

    /// Marks all damage-tracking non-cursor sessions dirty so parked frames capture on the next
    /// render pass.
    pub fn mark_all_content_dirty(&mut self) {
        self.mark_content_matching(|_| true);
    }

    fn mark_content_matching(&mut self, matches: impl Fn(&CaptureSourceTarget) -> bool) {
        for session in self.sessions.values_mut() {
            if session.tracks_content() && matches(&session.target) {
                session.dirty = true;
            }
        }
    }
    /// Marks all damage-tracking sessions targeting `output_name` dirty.
    pub fn mark_output_dirty(&mut self, output_name: &str) {
        self.mark_content_matching(
            |target| matches!(target,CaptureSourceTarget::Output(name) if name == output_name),
        );
    }
    /// Marks all damage-tracking content sessions targeting `CaptureSourceTarget::Output(_)` dirty.
    pub fn mark_all_outputs_dirty(&mut self) {
        self.mark_content_matching(|target| matches!(target, CaptureSourceTarget::Output(_)));
    }
    /// Marks all damage-tracking sessions targeting `CaptureSourceTarget::Toplevel(window_id)` dirty.
    pub fn mark_window_dirty(&mut self, window_id: WindowId) {
        self.mark_content_matching(|target| *target == CaptureSourceTarget::Toplevel(window_id));
    }
    /// Marks all damage-tracking cursor sessions (and content sessions with `paint_cursors`) dirty.
    pub fn mark_cursor_dirty(&mut self, cursor_image_changed: bool) {
        for session in self.sessions.values_mut() {
            if !session.tracks_damage() {
                continue;
            }
            let affected = session.paint_cursors() || (cursor_image_changed && session.is_cursor());
            if affected {
                session.dirty = true;
            }
        }
    }

    pub(super) fn update_paint_cursor_inside(
        &mut self,
        session_id: ImageCopySessionId,
        inside: bool,
    ) {
        if let Some(session) = self.sessions.get_mut(&session_id) {
            if inside || session.last_cursor_inside {
                session.dirty = true;
            }
            session.last_cursor_inside = inside;
        }
    }

    /// Stops every active capture session and cursor session targeting `output_name` (invoked
    /// when an output disconnects or is disabled), emitting `session.stopped()` and failing any
    /// pending frames with [`FailureReason::Stopped`].
    pub fn handle_output_removed(&mut self, output_name: &str) {
        self.stop_sessions_matching(
            |target| matches!(target, CaptureSourceTarget::Output(name) if name == output_name),
        );
    }

    /// Stops every active capture session and cursor session targeting `window_id` (invoked when
    /// a Wayland toplevel or X11 window closes), emitting `session.stopped()` and failing any
    /// pending frames with [`FailureReason::Stopped`].
    pub fn handle_window_removed(&mut self, window_id: WindowId) {
        self.stop_sessions_matching(|target| *target == CaptureSourceTarget::Toplevel(window_id));
    }

    /// Immediately aborts all pending capture frames and emits `leave` on entered cursor sessions
    /// when the session locks so zero pre-lock or lock-screen pixels or pointer positions ever
    /// leak.
    pub fn abort_all_for_session_lock(&mut self) {
        for frame in self.frames.values_mut() {
            frame.fail_pending(FailureReason::Unknown);
        }
        for pending in self.pending_async_shm.drain(..) {
            if pending.resource.is_alive() {
                pending.resource.failed(FailureReason::Unknown);
            }
        }
        for cursor in self.cursor_sessions.values_mut() {
            cursor.leave_on_lock();
        }
    }

    pub(super) fn allocate_session_id(&mut self) -> ImageCopySessionId {
        let id = ImageCopySessionId(self.next_session_id);
        self.next_session_id = self.next_session_id.saturating_add(1).max(1);
        id
    }

    pub(super) fn allocate_frame_id(&mut self) -> ImageCopyFrameId {
        let id = ImageCopyFrameId(self.next_frame_id);
        self.next_frame_id = self.next_frame_id.saturating_add(1).max(1);
        id
    }

    pub(super) fn allocate_cursor_session_id(&mut self) -> ImageCopyCursorSessionId {
        let id = ImageCopyCursorSessionId(self.next_cursor_session_id);
        self.next_cursor_session_id = self.next_cursor_session_id.saturating_add(1).max(1);
        id
    }

    pub(super) fn stop_session(&mut self, session_id: ImageCopySessionId) {
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return;
        };
        session.stop();
        if let Some(id) = session.live_frame {
            if let Some(frame) = self.frames.get_mut(&id) {
                frame.session_stopped = true;
                frame.fail_pending(FailureReason::Stopped);
            }
        } else {
            self.sessions.remove(&session_id);
        }
    }

    pub(super) fn stop_sessions_matching<F>(&mut self, mut predicate: F)
    where
        F: FnMut(&CaptureSourceTarget) -> bool,
    {
        let matching_sessions: Vec<ImageCopySessionId> = self
            .sessions
            .iter()
            .filter_map(|(&id, s)| (!s.stopped && predicate(&s.target)).then_some(id))
            .collect();
        for id in matching_sessions {
            self.stop_session(id);
        }

        let matching_cursors: Vec<ImageCopyCursorSessionId> = self
            .cursor_sessions
            .iter()
            .filter_map(|(&id, cs)| predicate(&cs.target).then_some(id))
            .collect();
        for cursor_id in matching_cursors {
            if let Some(mut cursor_session) = self.cursor_sessions.remove(&cursor_id) {
                cursor_session.stop();
            }
        }
    }

    pub(super) fn handle_session_destroyed(&mut self, session_id: ImageCopySessionId) {
        let remove_now = if let Some(session) = self.sessions.get_mut(&session_id) {
            session.resource_destroyed = true;
            session.live_frame.is_none()
        } else {
            false
        };
        if remove_now {
            self.sessions.remove(&session_id);
        }
    }

    pub(super) fn handle_frame_destroyed(&mut self, data: &ImageCopyFrameData) {
        data.release_session_slot();
        if data.id.0 == 0 {
            return;
        }
        if let Some(frame) = self.frames.remove(&data.id) {
            let remove_session = if let Some(session) = self.sessions.get_mut(&frame.session_id) {
                if session.live_frame == Some(data.id) {
                    session.live_frame = None;
                }
                (session.resource_destroyed || session.stopped) && session.live_frame.is_none()
            } else {
                false
            };
            if remove_session {
                self.sessions.remove(&frame.session_id);
            }
        }
    }

    pub(super) fn handle_cursor_session_destroyed(&mut self, cursor_id: ImageCopyCursorSessionId) {
        self.cursor_sessions.remove(&cursor_id);
    }
}

impl KylverState {
    /// Component 06 portal contract helper: returns `true` when at least one
    /// `ext_image_copy_capture_session_v1` capture session is active.
    ///
    /// Used by KMS Direct Scanout coordination (`OverlayBlockerKind::CaptureInProgress`) and
    /// `kylver-shell` screen-sharing status indicators.
    #[must_use]
    pub fn has_active_image_copy_captures(&self) -> bool {
        self.image_capture.has_active_sessions()
    }

    /// Component 06 portal contract helper: returns the number of currently active
    /// `ext_image_copy_capture_session_v1` sessions.
    #[must_use]
    pub fn image_copy_session_count(&self) -> usize {
        self.image_capture.active_session_count()
    }

    /// Returns `true` when at least one parked `ext_image_copy_capture_frame_v1` is ready for
    /// fulfillment on the next render pass.
    #[must_use]
    pub fn has_due_image_copy_captures(&self) -> bool {
        self.image_capture.has_due_frames()
    }

    #[must_use]
    pub fn has_active_output_image_copy_captures_for_output(&self, output_id: OutputId) -> bool {
        let Some(output_name) = self
            .outputs
            .get(output_id)
            .filter(|out| out.is_independent())
            .map(|out| out.info.name.as_str())
        else {
            return false;
        };
        let active_session = self.image_capture.sessions.values().any(|session| {
            session.is_active()
                && !session.is_cursor()
                && matches!(&session.target, CaptureSourceTarget::Output(name) if name == output_name)
        });
        if active_session {
            return true;
        }
        self.image_capture.frames.values().any(|frame| {
            frame.pending_capture
                && !frame.completed
                && self.image_capture.sessions.get(&frame.session_id).is_some_and(|session| {
                    !session.is_cursor()
                        && matches!(&session.target, CaptureSourceTarget::Output(name) if name == output_name)
                })
        })
    }

    #[must_use]
    pub fn has_due_output_image_copy_captures_for_output(&self, output_id: OutputId) -> bool {
        let Some(output_name) = self
            .outputs
            .get(output_id)
            .filter(|out| out.is_independent())
            .map(|out| out.info.name.as_str())
        else {
            return false;
        };
        self.image_capture.frames.values().any(|frame| {
            if !frame.pending_capture || frame.completed {
                return false;
            }
            let Some(session) = self.image_capture.sessions.get(&frame.session_id) else {
                return false;
            };
            if session.is_cursor() || (!session.dirty && session.has_delivered_frame) {
                return false;
            }
            matches!(&session.target, CaptureSourceTarget::Output(name) if name == output_name)
        })
    }

    /// Returns `true` when a parked `ext_image_copy_capture_frame_v1` targeting `output_id` is
    /// ready for fulfillment right now.
    #[must_use]
    pub fn has_due_image_copy_captures_for_output(&self, output_id: OutputId) -> bool {
        let Some(output_name) = self
            .outputs
            .get(output_id)
            .filter(|out| out.is_independent())
            .map(|out| out.info.name.as_str())
        else {
            return false;
        };
        self.image_capture.frames.values().any(|frame| {
            if !frame.pending_capture || frame.completed {
                return false;
            }
            let Some(session) = self.image_capture.sessions.get(&frame.session_id) else {
                return false;
            };
            if !session.dirty && session.has_delivered_frame {
                return false;
            }
            match &session.target {
                CaptureSourceTarget::Output(name) => name == output_name,
                CaptureSourceTarget::Toplevel(win_id) => {
                    self.core.output_for_window(*win_id) == Some(output_id)
                }
                CaptureSourceTarget::Invalid => false,
            }
        })
    }
}
