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
    pub(super) fn fail_pending(&mut self, reason: FailureReason) -> bool {
        if !self.pending_capture || self.completed {
            return false;
        }
        let was_waiting_dst = std::mem::take(&mut self.waiting_on_dst_fence);
        self.pending_capture = false;
        self.completed = true;
        self.attached_buffer = None;
        if self.resource.is_alive() {
            self.resource.failed(reason);
        }
        was_waiting_dst
    }
}

impl Default for ImageCopyCaptureManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ImageCopyCaptureManager {
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_session_id: 1,
            next_frame_id: 1,
            next_cursor_session_id: 1,
            next_dmabuf_job_id: 1,
            sessions: HashMap::new(),
            frames: HashMap::new(),
            pending_async_shm: VecDeque::new(),
            pending_async_dmabuf: HashMap::new(),
            pending_dst_fence_waits: Vec::new(),
            cancelled_dst_wait_frames: Vec::new(),
            pending_dmabuf_sync_registrations: Vec::new(),
            cancelled_async_dmabuf_jobs: Vec::new(),
            cursor_sessions: HashMap::new(),
            last_cursor_signature: None,
            last_pointer_location: None,
        }
    }

    #[must_use]
    pub fn active_session_count(&self) -> usize {
        self.sessions.values().filter(|s| s.is_active()).count()
    }

    #[must_use]
    pub fn active_cursor_session_count(&self) -> usize {
        self.cursor_sessions.values().filter(|c| !c.stopped).count()
    }

    #[must_use]
    pub fn has_active_sessions(&self) -> bool {
        self.sessions.values().any(ImageCopySession::is_active)
    }

    #[must_use]
    pub fn is_window_captured(&self, window_id: WindowId) -> bool {
        self.is_window_actively_captured(window_id)
    }

    #[must_use]
    pub fn has_active_toplevel_captures(&self) -> bool {
        self.sessions.values().any(|session| {
            session.is_active()
                && !session.is_cursor()
                && matches!(session.target, CaptureSourceTarget::Toplevel(_))
        })
    }

    #[must_use]
    pub fn is_window_actively_captured(&self, window_id: WindowId) -> bool {
        self.sessions.values().any(|session| {
            session.is_active()
                && !session.is_cursor()
                && session.target == CaptureSourceTarget::Toplevel(window_id)
        })
    }

    #[must_use]
    pub fn has_damage_tracking_sessions(&self) -> bool {
        self.sessions.values().any(ImageCopySession::tracks_damage)
    }

    #[must_use]
    pub fn has_in_flight_frames(&self) -> bool {
        !self.pending_async_shm.is_empty()
            || !self.pending_async_dmabuf.is_empty()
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
        let drained: Vec<_> = self.pending_async_shm.drain(..).collect();
        for pending in drained {
            self.restore_session_damage(pending.session_id, &pending.submitted_damage);
            if pending.resource.is_alive() {
                pending.resource.failed(FailureReason::Unknown);
            }
        }
    }

    #[must_use]
    pub fn has_due_frames(&self) -> bool {
        self.frames.values().any(|frame| {
            if !frame.pending_capture || frame.completed || frame.waiting_on_dst_fence {
                return false;
            }
            self.sessions
                .get(&frame.session_id)
                .is_some_and(|session| session.damage.is_due(session.has_delivered_frame))
        })
    }

    pub fn restore_session_damage(
        &mut self,
        session_id: ImageCopySessionId,
        prior: &SessionDamage,
    ) {
        if prior.is_empty() {
            return;
        }
        if let Some(session) = self.sessions.get_mut(&session_id)
            && !session.stopped
        {
            session.damage.restore(prior, session.current_size);
        }
    }

    pub fn mark_all_content_dirty(&mut self) {
        self.mark_content_matching(|_| true);
    }

    fn mark_content_matching(&mut self, matches: impl Fn(&CaptureSourceTarget) -> bool) {
        for session in self.sessions.values_mut() {
            if session.tracks_content() && matches(&session.target) {
                session.damage.mark_full();
            }
        }
    }

    fn add_content_damage_matching(
        &mut self,
        damage: &SessionDamage,
        matches: impl Fn(&CaptureSourceTarget) -> bool,
    ) {
        if damage.is_empty() {
            return;
        }
        for session in self.sessions.values_mut() {
            if session.tracks_content() && matches(&session.target) {
                session.damage.merge_from(damage, session.current_size);
            }
        }
    }

    pub fn mark_output_dirty(&mut self, output_name: &str) {
        self.mark_content_matching(
            |target| matches!(target, CaptureSourceTarget::Output(name) if name == output_name),
        );
    }

    pub fn mark_output_damage_rects(
        &mut self,
        output_name: &str,
        rects: &[kylver_gpu::PhysicalRect],
    ) {
        if rects.is_empty() {
            return;
        }
        let damage = SessionDamage::Rects(rects.to_vec());
        self.add_content_damage_matching(
            &damage,
            |target| matches!(target, CaptureSourceTarget::Output(name) if name == output_name),
        );
    }

    pub fn apply_output_frame_damage(
        &mut self,
        output_name: &str,
        frame_damage: &crate::backend::damage::FrameDamage,
    ) {
        let damage = from_frame_damage(frame_damage.clone());
        self.add_content_damage_matching(
            &damage,
            |target| matches!(target, CaptureSourceTarget::Output(name) if name == output_name),
        );
    }

    pub fn mark_all_outputs_dirty(&mut self) {
        self.mark_content_matching(|target| matches!(target, CaptureSourceTarget::Output(_)));
    }

    pub fn mark_all_outputs_damage_rects(&mut self, rects: &[kylver_gpu::PhysicalRect]) {
        if rects.is_empty() {
            return;
        }
        let damage = SessionDamage::Rects(rects.to_vec());
        self.add_content_damage_matching(&damage, |target| {
            matches!(target, CaptureSourceTarget::Output(_))
        });
    }

    pub fn mark_window_dirty(&mut self, window_id: WindowId) {
        self.mark_content_matching(|target| *target == CaptureSourceTarget::Toplevel(window_id));
    }

    pub fn mark_window_damage_rects(
        &mut self,
        window_id: WindowId,
        rects: &[kylver_gpu::PhysicalRect],
    ) {
        if rects.is_empty() {
            return;
        }
        let damage = SessionDamage::Rects(rects.to_vec());
        self.add_content_damage_matching(&damage, |target| {
            *target == CaptureSourceTarget::Toplevel(window_id)
        });
    }

    pub fn mark_cursor_dirty(&mut self, cursor_image_changed: bool) {
        for session in self.sessions.values_mut() {
            if !session.tracks_damage() {
                continue;
            }
            let affected = session.paint_cursors() || (cursor_image_changed && session.is_cursor());
            if affected {
                session.damage.mark_full();
            }
        }
    }

    pub(super) fn update_paint_cursor_rect(
        &mut self,
        session_id: ImageCopySessionId,
        new_rect: Option<kylver_gpu::PhysicalRect>,
        bounds: (u32, u32),
    ) {
        if let Some(session) = self.sessions.get_mut(&session_id) {
            if !session.paint_cursors() {
                return;
            }
            let old_rect = session.last_cursor_rect;
            if old_rect != new_rect {
                let effective_bounds = if bounds.0 > 0 && bounds.1 > 0 {
                    bounds
                } else {
                    session.current_size
                };
                let mut rects = Vec::with_capacity(2);
                if let Some(r) = old_rect {
                    rects.push(r);
                }
                if let Some(r) = new_rect {
                    rects.push(r);
                }
                session.damage.add_rects(&rects, effective_bounds);
            }
            session.last_cursor_rect = new_rect;
            session.last_cursor_inside = new_rect.is_some();
        }
    }

    pub fn handle_output_removed(&mut self, output_name: &str) {
        self.stop_sessions_matching(
            |target| matches!(target, CaptureSourceTarget::Output(name) if name == output_name),
        );
    }

    pub fn handle_window_removed(&mut self, window_id: WindowId) {
        self.stop_sessions_matching(|target| *target == CaptureSourceTarget::Toplevel(window_id));
    }

    pub fn abort_all_for_session_lock(&mut self) {
        let mut cancelled_dst = Vec::new();
        let mut restored = Vec::new();
        for (&frame_id, frame) in &mut self.frames {
            if frame.fail_pending(FailureReason::Unknown) {
                cancelled_dst.push(frame_id);
            }
            let prior = frame.submitted_damage.take();
            if !prior.is_empty() {
                restored.push((frame.session_id, prior));
            }
        }
        self.cancelled_dst_wait_frames.extend(cancelled_dst);
        for pending in self.pending_async_shm.drain(..) {
            restored.push((pending.session_id, pending.submitted_damage));
            if pending.resource.is_alive() {
                pending.resource.failed(FailureReason::Unknown);
            }
        }
        for (session_id, prior) in restored {
            self.restore_session_damage(session_id, &prior);
        }
        self.cancel_all_dmabuf_jobs_for_session_lock();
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
                if frame.fail_pending(FailureReason::Stopped) {
                    self.cancelled_dst_wait_frames.push(id);
                }
            }
            self.cancel_dmabuf_jobs_for_frame(id);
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
        self.cancel_dmabuf_jobs_for_frame(data.id);
        if let Some(frame) = self.frames.remove(&data.id) {
            if frame.waiting_on_dst_fence {
                self.cancelled_dst_wait_frames.push(data.id);
            }
            let remove_session = if let Some(session) = self.sessions.get_mut(&frame.session_id) {
                if session.live_frame == Some(data.id) {
                    session.live_frame = None;
                }
                if !session.stopped {
                    if !frame.submitted_damage.is_empty() {
                        session
                            .damage
                            .restore(&frame.submitted_damage, session.current_size);
                    } else if frame.waiting_on_dst_fence {
                        session.damage.mark_full();
                    }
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
    #[must_use]
    pub fn has_active_image_copy_captures(&self) -> bool {
        self.image_capture.has_active_sessions()
    }

    #[must_use]
    pub fn image_copy_session_count(&self) -> usize {
        self.image_capture.active_session_count()
    }

    #[must_use]
    pub fn has_due_image_copy_captures(&self) -> bool {
        self.image_capture.has_due_frames()
    }

    fn frame_is_due_with_pin_check(
        &self,
        frame: &ImageCopyFrame,
        skip_output: &impl Fn(OutputId) -> bool,
        can_pin_output: &impl Fn(OutputId) -> bool,
    ) -> bool {
        if !frame.pending_capture || frame.completed || frame.waiting_on_dst_fence {
            return false;
        }
        let Some(session) = self.image_capture.sessions.get(&frame.session_id) else {
            return true;
        };
        if !session.damage.is_due(session.has_delivered_frame) {
            return false;
        }
        if session.is_cursor() {
            return true;
        }
        let Some(geom) = resolve_target_geometry(self, &session.target) else {
            return true;
        };
        if geom.only_window.is_some() {
            return true;
        }
        if skip_output(geom.output_id) {
            return false;
        }
        let is_dmabuf = frame
            .attached_buffer
            .as_ref()
            .is_some_and(|buf| get_dmabuf(buf).is_ok());
        !is_dmabuf || can_pin_output(geom.output_id)
    }

    #[must_use]
    pub fn has_due_image_copy_captures_with_pin_check(
        &self,
        skip_output: impl Fn(OutputId) -> bool,
        can_pin_output: impl Fn(OutputId) -> bool,
    ) -> bool {
        self.image_capture
            .frames
            .values()
            .any(|frame| self.frame_is_due_with_pin_check(frame, &skip_output, &can_pin_output))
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
            if !frame.pending_capture || frame.completed || frame.waiting_on_dst_fence {
                return false;
            }
            let Some(session) = self.image_capture.sessions.get(&frame.session_id) else {
                return false;
            };
            if session.is_cursor() || !session.damage.is_due(session.has_delivered_frame) {
                return false;
            }
            matches!(&session.target, CaptureSourceTarget::Output(name) if name == output_name)
        })
    }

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
            if !frame.pending_capture || frame.completed || frame.waiting_on_dst_fence {
                return false;
            }
            let Some(session) = self.image_capture.sessions.get(&frame.session_id) else {
                return false;
            };
            if !session.damage.is_due(session.has_delivered_frame) {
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
