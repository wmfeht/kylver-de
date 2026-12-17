// SPDX-License-Identifier: MIT

//! Frame completion and ownership transfer to snapshot, PipeWire, or cursor consumers.
use tracing::debug;

use super::*;
use ext_image_copy_capture_frame_v1::Event;

impl CaptureClientState {
    pub(super) fn frame_metadata(&mut self, key: FrameDispatchKey, event: Event) {
        if let Some(frame) = self.metadata_frame(key) {
            frame.record_metadata(event);
        }
    }

    fn metadata_frame(&mut self, key: FrameDispatchKey) -> Option<&mut InFlightFrame> {
        match key {
            FrameDispatchKey::Snapshot(id) => self
                .snapshots
                .get_mut(&id)
                .and_then(|snap| snap.in_flight.as_mut()),
            FrameDispatchKey::Continuous(id) => self
                .sessions
                .get_mut(&id)
                .and_then(|session| session.in_flight.as_mut()),
            FrameDispatchKey::Cursor(_) => None,
        }
    }
}

impl InFlightFrame {
    pub(super) fn destroy(self) {
        self.proxy.destroy();
    }

    fn record_metadata(&mut self, event: Event) {
        match event {
            Event::Transform {
                transform: WEnum::Value(transform),
            } => self.transform = transform,
            Event::Damage {
                x,
                y,
                width,
                height,
            } => self.damage.push(DamageRect {
                x,
                y,
                width,
                height,
            }),
            Event::PresentationTime {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
            } => {
                self.presentation_time_ns =
                    Some(combine_presentation_time_ns(tv_sec_hi, tv_sec_lo, tv_nsec))
            }
            _ => {}
        }
    }
}

impl CaptureClientState {
    pub(super) fn frame_ready(&mut self, key: FrameDispatchKey, qh: &QueueHandle<Self>) {
        match key {
            FrameDispatchKey::Snapshot(id) => {
                if let Some(mut snap) = self.snapshots.remove(&id) {
                    let result = snap.read_image();
                    snap.finish(result);
                }
            }
            FrameDispatchKey::Continuous(id) => {
                if let Some(session) = self.sessions.get_mut(&id)
                    && !session.deliver_frame()
                {
                    return;
                }
                self.maybe_schedule_continuous_frame(id, qh);
            }
            FrameDispatchKey::Cursor(id) => {
                if let Some(session) = self.sessions.get_mut(&id)
                    && let Some(cursor) = &mut session.cursor
                {
                    cursor.deliver_bitmap(&session.event_tx);
                }
                self.maybe_schedule_cursor_frame(id, qh);
            }
        }
    }

    pub(super) fn frame_failed(
        &mut self,
        key: FrameDispatchKey,
        reason: WEnum<FailureReason>,
        qh: &QueueHandle<Self>,
    ) {
        match key {
            FrameDispatchKey::Snapshot(id) => self.snapshot_failed(id, reason, qh),
            FrameDispatchKey::Continuous(id) => self.content_failed(id, reason, qh),
            FrameDispatchKey::Cursor(id) => self.cursor_failed(id, reason, qh),
        }
    }

    fn snapshot_failed(
        &mut self,
        snapshot_id: u64,
        reason: WEnum<FailureReason>,
        qh: &QueueHandle<Self>,
    ) {
        let Some(snap) = self.snapshots.get_mut(&snapshot_id) else {
            return;
        };
        if let Some(frame) = snap.in_flight.take() {
            frame.discard(&mut snap.pool);
        }
        if matches!(reason, WEnum::Value(FailureReason::BufferConstraints))
            && snap.retries < MAX_SNAPSHOT_RETRIES
        {
            snap.retries += 1;
            self.schedule_snapshot_frame(snapshot_id, qh);
        } else if let Some(snap) = self.snapshots.remove(&snapshot_id) {
            snap.finish(Err(CaptureError::CaptureFailed(format!(
                "compositor failed snapshot frame: {reason:?}"
            ))));
        }
    }

    fn content_failed(
        &mut self,
        session_id: u64,
        reason: WEnum<FailureReason>,
        qh: &QueueHandle<Self>,
    ) {
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return;
        };
        let Some(frame) = session.in_flight.take() else {
            return;
        };
        frame.discard(&mut session.pool);
        match reason {
            WEnum::Value(FailureReason::Stopped) => {
                if let Some(session) = self.sessions.remove(&session_id) {
                    session.destroy(Some(StopReason::CompositorStopped));
                }
            }
            WEnum::Value(FailureReason::BufferConstraints) => {
                session.retry_deadline = None;
                self.maybe_schedule_continuous_frame(session_id, qh);
            }
            other => {
                // Unknown or future failure reason (e.g. session locked): schedule
                // a bounded backoff retry so capture resumes automatically on
                // unlock without tight-spinning.
                debug!(
                    session_id,
                    ?other,
                    "continuous capture frame failed; scheduling backoff retry"
                );
                if session.active() {
                    session.retry_deadline = Some(Instant::now() + UNKNOWN_FAILURE_RETRY_BACKOFF);
                }
            }
        }
    }

    fn cursor_failed(
        &mut self,
        session_id: u64,
        reason: WEnum<FailureReason>,
        qh: &QueueHandle<Self>,
    ) {
        let Some(session) = self.sessions.get_mut(&session_id) else {
            return;
        };
        let Some(cursor) = session.cursor.as_mut() else {
            return;
        };
        let Some(frame) = cursor.in_flight.take() else {
            return;
        };
        frame.discard(&mut cursor.pool);
        match reason {
            WEnum::Value(FailureReason::BufferConstraints) => {
                cursor.retry_deadline = None;
                self.maybe_schedule_cursor_frame(session_id, qh);
            }
            WEnum::Value(FailureReason::Stopped) => {
                cursor.stopped = true;
                cursor.retry_deadline = None;
            }
            other => {
                debug!(
                    session_id,
                    ?other,
                    "cursor capture frame failed; scheduling backoff retry"
                );
                if session.paused || session.stopped {
                    return;
                }
                if !cursor.stopped {
                    cursor.retry_deadline = Some(Instant::now() + UNKNOWN_FAILURE_RETRY_BACKOFF);
                }
            }
        }
    }
}

impl InFlightFrame {
    fn discard(self, pool: &mut Option<ShmBufferPool>) {
        let slot_idx = self.slot_index;
        self.destroy();
        if let Some(pool) = pool {
            let _ = pool.release_slot(slot_idx);
        }
    }
}

impl SnapshotCapture {
    fn read_image(&mut self) -> Result<CapturedImage, CaptureError> {
        let frame = self.in_flight.take().ok_or_else(|| {
            CaptureError::CaptureFailed("snapshot frame ready with no active frame".to_owned())
        })?;
        let slot_idx = frame.slot_index;
        frame.destroy();
        let pool = self.pool.as_ref().ok_or_else(|| {
            CaptureError::CaptureFailed("missing snapshot buffer pool".to_owned())
        })?;
        let slot = pool.slot(slot_idx).ok_or_else(|| {
            CaptureError::CaptureFailed("missing snapshot buffer slot".to_owned())
        })?;
        let geom = slot.geometry();
        CapturedImage::new(geom.width, geom.height, slot.read_rgba8()?)
    }
}

impl ContinuousCaptureSession {
    /// Return false only when an actual frame was discarded due to pause/stop.
    fn deliver_frame(&mut self) -> bool {
        let Some(mut frame) = self.in_flight.take() else {
            return true;
        };
        self.retry_deadline = None;
        let slot_idx = frame.slot_index;
        let transform = frame.transform;
        let damage = std::mem::take(&mut frame.damage);
        let pts = frame.presentation_time_ns;
        frame.destroy();

        if !self.active() {
            if let Some(ref mut pool) = self.pool {
                let _ = pool.release_slot(slot_idx);
            }
            return false;
        }

        if let Some(ref mut pool) = self.pool {
            let pool_generation = pool.generation();
            let frame_payload = pool.slot(slot_idx).and_then(|slot| {
                let fd = slot.dup_cloexec_fd().ok()?;
                Some((slot.geometry(), slot.format(), fd))
            });
            if let Some((geom, format, memfd)) = frame_payload
                && pool.mark_queued_in_pipewire(slot_idx).is_ok()
            {
                let cursor = self.cursor.as_ref().map(|c| c.state.clone());
                let _ = self
                    .event_tx
                    .send(CaptureSessionEvent::FrameReady(CapturedFrame {
                        session_id: self.session_id,
                        width: geom.width,
                        height: geom.height,
                        stride: geom.stride,
                        format,
                        memfd,
                        byte_size: geom.byte_size,
                        slot_index: slot_idx,
                        pool_generation,
                        transform,
                        damage,
                        presentation_time_ns: pts,
                        cursor,
                    }));
            } else {
                let _ = pool.release_slot(slot_idx);
            }
        }
        true
    }
}

impl CursorCaptureSubsession {
    fn deliver_bitmap(&mut self, event_tx: &mpsc::UnboundedSender<CaptureSessionEvent>) {
        let Some(frame) = self.in_flight.take() else {
            return;
        };
        self.retry_deadline = None;
        let slot_idx = frame.slot_index;
        frame.destroy();
        if let Some(ref mut pool) = self.pool {
            if let Some(slot) = pool.slot(slot_idx)
                && self.state.read_bitmap(slot)
            {
                let _ = event_tx.send(CaptureSessionEvent::CursorUpdated(self.state.clone()));
            }
            let _ = pool.release_slot(slot_idx);
        }
    }
}

impl CursorState {
    fn read_bitmap(&mut self, slot: &crate::dmabuf_pool::ShmBufferSlot) -> bool {
        let geom = slot.geometry();
        let mut bytes = vec![0_u8; geom.byte_size];
        if slot.read_bytes(&mut bytes).is_ok() {
            self.bitmap_width = geom.width;
            self.bitmap_height = geom.height;
            self.bitmap_stride = geom.stride;
            self.bitmap_format = slot.format();
            self.bitmap_bytes = Some(bytes);
            self.generation = self.generation.saturating_add(1);
            true
        } else {
            false
        }
    }
}
