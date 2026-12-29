// SPDX-License-Identifier: MIT

use std::os::fd::AsFd;

use tracing::warn;

use crate::pw_stream::PwBufferExport;

use super::*;

struct SessionStart {
    session_id: u64,
    target: CaptureTarget,
    cursor_mode: CursorMode,
    start_paused: bool,
    external_buffers: bool,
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
                external_buffers,
                event_tx,
            } => self.start_session(
                SessionStart {
                    session_id,
                    target,
                    cursor_mode,
                    start_paused,
                    external_buffers,
                    event_tx,
                },
                qh,
            ),
            CaptureSessionCommand::Pause { session_id } => self.pause_session(session_id),
            CaptureSessionCommand::Resume { session_id } => {
                self.resume_session(session_id);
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
            CaptureSessionCommand::RegisterBuffer {
                session_id,
                pool_generation,
                slot_id,
                buffer,
            } => self.register_external_buffer(session_id, pool_generation, slot_id, buffer, qh),
            CaptureSessionCommand::UnregisterBuffer {
                session_id,
                pool_generation,
                slot_id,
            } => self.unregister_external_buffer(session_id, pool_generation, slot_id),
            CaptureSessionCommand::OfferSlot {
                session_id,
                pool_generation,
                slot_id,
            } => {
                self.offer_external_slot(session_id, pool_generation, slot_id);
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

    fn pause_session(&mut self, id: u64) {
        if let Some(session) = self.sessions.get_mut(&id) {
            session.pause_and_drain_leases();
        }
    }

    fn resume_session(&mut self, id: u64) {
        if let Some(session) = self.sessions.get_mut(&id) {
            session.paused = false;
            session.clear_retries();
        }
    }

    fn register_external_buffer(
        &mut self,
        session_id: u64,
        pool_generation: u64,
        slot_id: u64,
        buffer: PwBufferExport,
        qh: &QueueHandle<Self>,
    ) {
        let shm = self.shm.clone();
        let dmabuf = self.dmabuf.clone();
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return;
        };
        if !session.external_buffers || pool_generation < session.external_pool_generation {
            return;
        }
        if pool_generation > session.external_pool_generation {
            session.replace_external_generation(pool_generation);
        }
        let imported = import_external_buffer(&buffer, shm.as_ref(), dmabuf.as_ref(), qh);
        match imported {
            Ok((wl_buffer, wl_pool, meta)) => {
                session.insert_external_slot(slot_id, wl_buffer, wl_pool, meta);
            }
            Err(err) => {
                warn!(
                    session_id,
                    pool_generation,
                    slot_id,
                    error = %err,
                    "failed to import PipeWire external buffer into Wayland WlBuffer"
                );
            }
        }
    }

    fn unregister_external_buffer(&mut self, session_id: u64, pool_generation: u64, slot_id: u64) {
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return;
        };
        if pool_generation != session.external_pool_generation {
            return;
        }
        session.remove_external_slot(slot_id);
    }

    fn offer_external_slot(&mut self, session_id: u64, pool_generation: u64, slot_id: u64) {
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return;
        };
        if !session.external_buffers
            || !session.active()
            || pool_generation != session.external_pool_generation
            || session.external_slots.get(slot_id).is_none()
        {
            session.return_slot_unused(pool_generation, slot_id, false);
            return;
        }
        if !session.leased_queue.contains(&(pool_generation, slot_id)) {
            session.leased_queue.push_back((pool_generation, slot_id));
        }
    }

    fn start_session(&mut self, start: SessionStart, qh: &QueueHandle<Self>) {
        let SessionStart {
            session_id,
            target,
            cursor_mode,
            start_paused,
            external_buffers,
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
                external_buffers,
                external_pool_generation: 0,
                external_slots: ExternalSlotRegistry::new(),
                external_slot_meta: HashMap::new(),
                leased_queue: VecDeque::new(),
                slot_damage: HashMap::new(),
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

fn import_external_buffer(
    buffer: &PwBufferExport,
    shm: Option<&WlShm>,
    dmabuf: Option<&ZwpLinuxDmabufV1>,
    qh: &QueueHandle<CaptureClientState>,
) -> Result<(WlBuffer, Option<WlShmPool>, ExternalSlotMeta), CaptureError> {
    match buffer {
        PwBufferExport::Dmabuf(desc) => {
            let dmabuf_global = dmabuf.ok_or(CaptureError::MissingGlobal("zwp_linux_dmabuf_v1"))?;
            let wl_buffer = import_dmabuf_wl_buffer(dmabuf_global, desc, qh, (), ())?;
            let stride = desc.planes.first().map(|p| p.stride).unwrap_or(0);
            Ok((
                wl_buffer,
                None,
                ExternalSlotMeta {
                    width: desc.width,
                    height: desc.height,
                    stride,
                    format: desc.format,
                },
            ))
        }
        PwBufferExport::MemFd {
            fd,
            width,
            height,
            stride,
            format,
            byte_size,
        } => {
            let shm_global = shm.ok_or(CaptureError::MissingGlobal("wl_shm"))?;
            let wl_fmt = format
                .try_to_wl_shm()
                .ok_or(PoolError::NoCompatibleFormat)?;
            let size_i32 =
                i32::try_from(*byte_size).map_err(|_| PoolError::ArithmeticOverflow {
                    width: *width,
                    height: *height,
                    operation: "external memfd byte_size to i32",
                })?;
            let width_i32 = i32::try_from(*width).map_err(|_| PoolError::ArithmeticOverflow {
                width: *width,
                height: *height,
                operation: "external memfd width to i32",
            })?;
            let height_i32 = i32::try_from(*height).map_err(|_| PoolError::ArithmeticOverflow {
                width: *width,
                height: *height,
                operation: "external memfd height to i32",
            })?;
            let stride_i32 = i32::try_from(*stride).map_err(|_| PoolError::ArithmeticOverflow {
                width: *width,
                height: *height,
                operation: "external memfd stride to i32",
            })?;
            let pool = shm_global.create_pool(fd.as_fd(), size_i32, qh, ());
            let wl_buffer =
                pool.create_buffer(0, width_i32, height_i32, stride_i32, wl_fmt, qh, ());
            Ok((
                wl_buffer,
                Some(pool),
                ExternalSlotMeta {
                    width: *width,
                    height: *height,
                    stride: *stride,
                    format: *format,
                },
            ))
        }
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

pub(super) fn reset_all_slot_damage(slot_damage: &mut HashMap<u64, SlotDamage>) {
    for dmg in slot_damage.values_mut() {
        *dmg = SlotDamage::UnknownFull;
    }
}

impl ContinuousCaptureSession {
    pub(super) fn active(&self) -> bool {
        !self.paused && !self.stopped
    }

    pub(super) fn return_slot_unused(&self, pool_generation: u64, slot_id: u64, retry_lease: bool) {
        let _ = self.event_tx.send(CaptureSessionEvent::SlotReturnedUnused {
            pool_generation,
            slot_id,
            retry_lease,
        });
    }

    fn pause_and_drain_leases(&mut self) {
        self.paused = true;
        self.clear_retries();
        reset_all_slot_damage(&mut self.slot_damage);
        while let Some((pool_generation, slot_id)) = self.leased_queue.pop_front() {
            self.return_slot_unused(pool_generation, slot_id, false);
        }
    }

    fn replace_external_generation(&mut self, next_generation: u64) {
        while let Some((pool_generation, slot_id)) = self.leased_queue.pop_front() {
            self.return_slot_unused(pool_generation, slot_id, false);
        }
        self.slot_damage.clear();
        self.external_slot_meta.clear();
        self.external_slots.clear();
        self.external_pool_generation = next_generation;
    }

    fn insert_external_slot(
        &mut self,
        slot_id: u64,
        wl_buffer: WlBuffer,
        wl_pool: Option<WlShmPool>,
        meta: ExternalSlotMeta,
    ) {
        self.external_slots.insert(slot_id, wl_buffer, wl_pool);
        self.external_slot_meta.insert(slot_id, meta);
        reset_all_slot_damage(&mut self.slot_damage);
        self.slot_damage.insert(slot_id, SlotDamage::UnknownFull);
    }

    fn remove_external_slot(&mut self, slot_id: u64) {
        self.leased_queue.retain(|&(_, id)| id != slot_id);
        self.slot_damage.remove(&slot_id);
        self.external_slot_meta.remove(&slot_id);
        let _ = self.external_slots.remove(slot_id);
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
        if self.external_buffers {
            return;
        }
        let Some(pool) = &mut self.pool else { return };
        let changed = pool.geometry() != format.geometry || pool.format() != format.format;
        if changed && self.in_flight.is_none() {
            let _ = pool.resize(format.geometry.width, format.geometry.height, format.format);
        }
    }
}
