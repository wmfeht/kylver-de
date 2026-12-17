// SPDX-License-Identifier: MIT

//! Continuous session commands and retry deadlines.
use super::*;

struct SessionStart {
    session_id: u64,
    target: CaptureTarget,
    cursor_mode: CursorMode,
    start_paused: bool,
    event_tx: mpsc::UnboundedSender<CaptureSessionEvent>,
}

impl CaptureClientState {
    pub(super) fn earliest_retry_deadline(&self) -> Option<Instant> {
        self.sessions
            .values()
            .filter(|s| s.active())
            .filter_map(ContinuousCaptureSession::next_retry)
            .min()
    }

    pub(super) fn fire_due_retries(&mut self, now: Instant, qh: &QueueHandle<Self>) {
        let mut due_content = Vec::new();
        let mut due_cursor = Vec::new();
        for (&session_id, session) in &mut self.sessions {
            if !session.active() {
                session.clear_retries();
                continue;
            }
            if take_due(&mut session.retry_deadline, now) {
                due_content.push(session_id);
            }
            if session
                .cursor
                .as_mut()
                .is_some_and(|cursor| !cursor.stopped && take_due(&mut cursor.retry_deadline, now))
            {
                due_cursor.push(session_id);
            }
        }
        for session_id in due_content {
            self.maybe_schedule_continuous_frame(session_id, qh);
        }
        for session_id in due_cursor {
            self.maybe_schedule_cursor_frame(session_id, qh);
        }
    }

    pub(super) fn handle_session_command(
        &mut self,
        cmd: CaptureSessionCommand,
        qh: &QueueHandle<Self>,
    ) {
        match cmd {
            CaptureSessionCommand::Start {
                session_id,
                target,
                cursor_mode,
                start_paused,
                event_tx,
            } => self.start_session(
                SessionStart {
                    session_id,
                    target,
                    cursor_mode,
                    start_paused,
                    event_tx,
                },
                qh,
            ),
            CaptureSessionCommand::Pause { session_id } => self.set_paused(session_id, true),
            CaptureSessionCommand::Resume { session_id } => {
                self.set_paused(session_id, false);
                self.maybe_schedule_continuous_frame(session_id, qh);
                self.maybe_schedule_cursor_frame(session_id, qh);
            }
            CaptureSessionCommand::ReleaseSlot {
                session_id,
                pool_generation,
                slot_index,
            } => {
                if let Some(pool) = self
                    .sessions
                    .get_mut(&session_id)
                    .and_then(|s| s.pool.as_mut())
                    && pool.generation() == pool_generation
                {
                    let _ = pool.release_slot(slot_index);
                }
                self.maybe_schedule_continuous_frame(session_id, qh);
            }
            CaptureSessionCommand::UpdateFormat { session_id, format } => {
                if let Some(session) = self.sessions.get_mut(&session_id) {
                    session.update_format(format);
                }
                self.maybe_schedule_continuous_frame(session_id, qh);
            }
            CaptureSessionCommand::Stop { session_id } => {
                if let Some(session) = self.sessions.remove(&session_id) {
                    session.destroy(Some(StopReason::Requested));
                }
            }
        }
    }

    fn set_paused(&mut self, id: u64, paused: bool) {
        if let Some(session) = self.sessions.get_mut(&id) {
            session.paused = paused;
            session.clear_retries();
        }
    }

    fn start_session(&mut self, start: SessionStart, qh: &QueueHandle<Self>) {
        let SessionStart {
            session_id,
            target,
            cursor_mode,
            start_paused,
            event_tx,
        } = start;
        if let Some(existing) = self.sessions.remove(&session_id) {
            existing.destroy(Some(StopReason::Requested));
        }
        let Some(capture_mgr) = self.capture_mgr.clone() else {
            let _ = event_tx.send(CaptureSessionEvent::Stopped {
                reason: StopReason::TargetUnavailable,
            });
            return;
        };
        if self.shm.is_none() {
            let _ = event_tx.send(CaptureSessionEvent::Stopped {
                reason: StopReason::TargetUnavailable,
            });
            return;
        }
        let Ok(source) = self.create_capture_source(&target, qh) else {
            let _ = event_tx.send(CaptureSessionEvent::Stopped {
                reason: StopReason::TargetUnavailable,
            });
            return;
        };

        let session = capture_mgr.create_session(
            &source,
            cursor_mode.to_capture_options(),
            qh,
            SessionDispatchKey::Continuous(session_id),
        );

        let cursor = if cursor_mode.uses_cursor_session() {
            self.pointer.as_ref().map(|pointer| {
                CursorCaptureSubsession::new(
                    capture_mgr.create_pointer_cursor_session(&source, pointer, qh, session_id),
                    session_id,
                    qh,
                )
            })
        } else {
            None
        };

        self.sessions.insert(
            session_id,
            ContinuousCaptureSession {
                session_id,
                source,
                session,
                cursor,
                pending_constraints: PendingConstraints::default(),
                constraints: None,
                preferred_format: None,
                pool: None,
                in_flight: None,
                retry_deadline: None,
                paused: start_paused,
                stopped: false,
                event_tx,
            },
        );
    }
}

impl CursorCaptureSubsession {
    fn new(
        cursor_session: ExtImageCopyCaptureCursorSessionV1,
        session_id: u64,
        qh: &QueueHandle<CaptureClientState>,
    ) -> Self {
        let inner_session =
            cursor_session.get_capture_session(qh, SessionDispatchKey::Cursor(session_id));
        Self {
            cursor_session,
            inner_session,
            pending_constraints: PendingConstraints::default(),
            constraints: None,
            pool: None,
            in_flight: None,
            retry_deadline: None,
            state: CursorState::default(),
            stopped: false,
        }
    }
}

fn take_due(deadline: &mut Option<Instant>, now: Instant) -> bool {
    deadline.take_if(|at| *at <= now).is_some()
}

impl ContinuousCaptureSession {
    pub(super) fn active(&self) -> bool {
        !self.paused && !self.stopped
    }

    fn clear_retries(&mut self) {
        self.retry_deadline = None;
        if let Some(cursor) = &mut self.cursor {
            cursor.retry_deadline = None;
        }
    }

    fn next_retry(&self) -> Option<Instant> {
        let cursor = self
            .cursor
            .as_ref()
            .filter(|c| !c.stopped)
            .and_then(|c| c.retry_deadline);
        self.retry_deadline.into_iter().chain(cursor).min()
    }

    fn update_format(&mut self, format: NegotiatedFormat) {
        self.preferred_format = Some(format.format);
        let Some(pool) = &mut self.pool else { return };
        let changed = pool.geometry() != format.geometry || pool.format() != format.format;
        if changed && self.in_flight.is_none() {
            let _ = pool.resize(format.geometry.width, format.geometry.height, format.format);
        }
    }
}
