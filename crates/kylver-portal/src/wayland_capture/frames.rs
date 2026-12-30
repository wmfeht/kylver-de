// SPDX-License-Identifier: MIT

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
        let slot = frame.slot;
        frame.discard(&mut session.pool);
        match reason {
            WEnum::Value(FailureReason::Stopped) => {
                if let Some(session) = self.sessions.remove(&session_id) {
                    session.destroy(Some(StopReason::CompositorStopped));
                }
            }
            WEnum::Value(FailureReason::BufferConstraints) => {
                session.on_external_frame_failed(slot);
                session.retry_deadline = None;
                self.maybe_schedule_continuous_frame(session_id, qh);
            }
            other => {
                session.on_external_frame_failed(slot);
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
        let slot = self.slot;
        self.destroy();
        if let (InFlightSlot::Pool(slot_idx), Some(pool)) = (slot, pool) {
            let _ = pool.release_slot(slot_idx);
        }
    }
}

impl SnapshotCapture {
    fn read_image(&mut self) -> Result<CapturedImage, CaptureError> {
        let frame = self.in_flight.take().ok_or_else(|| {
            CaptureError::CaptureFailed("snapshot frame ready with no active frame".to_owned())
        })?;
        let InFlightSlot::Pool(slot_idx) = frame.slot else {
            frame.destroy();
            return Err(CaptureError::CaptureFailed(
                "unexpected external slot in snapshot capture".to_owned(),
            ));
        };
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

pub(super) fn accumulate_other_slot_damage(
    slot_damage: &mut HashMap<u64, SlotDamage>,
    ready_slot_id: u64,
    damage: &[DamageRect],
) {
    for (&other_id, entry) in slot_damage.iter_mut() {
        if other_id == ready_slot_id {
            continue;
        }
        if damage.is_empty() {
            *entry = SlotDamage::UnknownFull;
            continue;
        }
        if let SlotDamage::Rects(rects) = entry {
            rects.extend_from_slice(damage);
            if rects.len() > crate::pw_stream::MAX_DAMAGE_RECTS {
                *entry = SlotDamage::UnknownFull;
            }
        }
    }
    slot_damage.insert(ready_slot_id, SlotDamage::Rects(Vec::new()));
}

pub(super) fn advance_frame_deadline(
    prev_deadline: Option<Instant>,
    now: Instant,
    interval: Duration,
) -> Instant {
    match prev_deadline {
        Some(prev) => {
            let next = prev + interval;
            if next <= now { now + interval } else { next }
        }
        None => now + interval,
    }
}

impl ContinuousCaptureSession {
    fn on_external_frame_failed(&mut self, slot: InFlightSlot) {
        let InFlightSlot::External {
            pool_generation,
            slot_id,
        } = slot
        else {
            return;
        };
        sessions::reset_all_slot_damage(&mut self.slot_damage);
        if pool_generation == self.external_pool_generation
            && self.external_slots.get(slot_id).is_some()
        {
            self.return_slot_unused(pool_generation, slot_id, true);
        }
    }

    fn deliver_frame(&mut self) -> bool {
        let Some(mut frame) = self.in_flight.take() else {
            return true;
        };
        self.retry_deadline = None;
        let slot = frame.slot;
        let transform = frame.transform;
        let damage = std::mem::take(&mut frame.damage);
        let pts = frame.presentation_time_ns;
        frame.destroy();

        let delivered = match slot {
            InFlightSlot::External {
                pool_generation,
                slot_id,
            } => self.deliver_external_frame(pool_generation, slot_id, transform, damage, pts),
            InFlightSlot::Pool(slot_idx) => {
                self.deliver_pool_frame(slot_idx, transform, damage, pts)
            }
        };
        if delivered && let Some(interval) = self.min_frame_interval {
            self.next_capture_deadline = Some(advance_frame_deadline(
                self.next_capture_deadline,
                Instant::now(),
                interval,
            ));
        }
        delivered
    }

    fn deliver_external_frame(
        &mut self,
        pool_generation: u64,
        slot_id: u64,
        transform: wl_output::Transform,
        damage: Vec<DamageRect>,
        presentation_time_ns: Option<u64>,
    ) -> bool {
        if !self.active() {
            sessions::reset_all_slot_damage(&mut self.slot_damage);
            self.return_slot_unused(pool_generation, slot_id, false);
            return false;
        }
        let meta = (pool_generation == self.external_pool_generation)
            .then(|| self.external_slot_meta.get(&slot_id).copied())
            .flatten();
        let Some(meta) = meta.filter(|_| self.external_slots.get(slot_id).is_some()) else {
            self.return_slot_unused(pool_generation, slot_id, false);
            return true;
        };
        accumulate_other_slot_damage(&mut self.slot_damage, slot_id, &damage);
        let cursor = self.cursor.as_ref().map(|c| c.state.clone());
        let _ = self
            .event_tx
            .send(CaptureSessionEvent::SlotFrameReady(SlotCapturedFrame {
                session_id: self.session_id,
                width: meta.width,
                height: meta.height,
                stride: meta.stride,
                format: meta.format,
                pool_generation,
                slot_id,
                transform,
                damage,
                presentation_time_ns,
                cursor,
            }));
        true
    }

    fn deliver_pool_frame(
        &mut self,
        slot_idx: usize,
        transform: wl_output::Transform,
        damage: Vec<DamageRect>,
        pts: Option<u64>,
    ) -> bool {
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
        let slot = frame.slot;
        frame.destroy();
        let InFlightSlot::Pool(slot_idx) = slot else {
            return;
        };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_damage_accumulates_onto_other_slots_and_clears_ready_slot() {
        let mut map = HashMap::from([
            (1_u64, SlotDamage::Rects(Vec::new())),
            (2_u64, SlotDamage::Rects(Vec::new())),
            (3_u64, SlotDamage::UnknownFull),
        ]);
        let r1 = DamageRect {
            x: 10,
            y: 20,
            width: 30,
            height: 40,
        };
        accumulate_other_slot_damage(&mut map, 1, &[r1]);
        assert_eq!(map.get(&1), Some(&SlotDamage::Rects(Vec::new())));
        assert_eq!(map.get(&2), Some(&SlotDamage::Rects(vec![r1])));
        assert_eq!(map.get(&3), Some(&SlotDamage::UnknownFull));

        let many: Vec<DamageRect> = (0..=crate::pw_stream::MAX_DAMAGE_RECTS)
            .map(|i| DamageRect {
                x: i32::try_from(i).unwrap_or(0),
                y: 0,
                width: 4,
                height: 4,
            })
            .collect();
        accumulate_other_slot_damage(&mut map, 1, &many);
        assert_eq!(map.get(&1), Some(&SlotDamage::Rects(Vec::new())));
        assert_eq!(map.get(&2), Some(&SlotDamage::UnknownFull));

        map.insert(2, SlotDamage::Rects(vec![r1]));
        accumulate_other_slot_damage(&mut map, 1, &[]);
        assert_eq!(map.get(&2), Some(&SlotDamage::UnknownFull));

        map.insert(1, SlotDamage::Rects(vec![r1]));
        sessions::reset_all_slot_damage(&mut map);
        assert!(map.values().all(|v| *v == SlotDamage::UnknownFull));
    }

    #[test]
    fn advance_frame_deadline_tracks_phase_without_idle_bursts() {
        let t0 = Instant::now();
        let interval = Duration::from_millis(16);

        let d1 = advance_frame_deadline(None, t0, interval);
        assert_eq!(d1, t0 + interval);

        // Frame delivered 4ms past deadline due to VBlank quantization preserves phase.
        let d2 = advance_frame_deadline(Some(d1), d1 + Duration::from_millis(4), interval);
        assert_eq!(d2, d1 + interval);

        // Idle gap longer than one interval resets phase from `now` so no catch-up burst fires.
        let idle_now = d2 + Duration::from_millis(100);
        let d3 = advance_frame_deadline(Some(d2), idle_now, interval);
        assert_eq!(d3, idle_now + interval);
    }
}
