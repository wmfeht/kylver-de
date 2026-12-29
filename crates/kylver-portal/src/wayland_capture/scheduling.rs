// SPDX-License-Identifier: MIT

use tracing::warn;

use super::*;
use crate::dmabuf_pool::DEFAULT_POOL_SLOTS;

impl CaptureClientState {
    fn choose_shm_format(
        shm_formats: &[wl_shm::Format],
        preferred: Option<PixelFormat>,
    ) -> Option<PixelFormat> {
        if let Some(pref) = preferred
            && shm_formats.contains(&pref.to_wl_shm())
        {
            return Some(pref);
        }
        PixelFormat::PREFERRED_ORDER
            .into_iter()
            .find(|fmt| shm_formats.contains(&fmt.to_wl_shm()))
    }

    pub(super) fn schedule_snapshot_frame(&mut self, snapshot_id: u64, qh: &QueueHandle<Self>) {
        if let Err(err) = self.try_snapshot_frame(snapshot_id, qh)
            && let Some(snap) = self.snapshots.remove(&snapshot_id)
        {
            snap.finish(Err(err));
        }
    }

    fn try_snapshot_frame(
        &mut self,
        snapshot_id: u64,
        qh: &QueueHandle<Self>,
    ) -> Result<(), CaptureError> {
        let shm = self
            .shm
            .clone()
            .ok_or(CaptureError::MissingGlobal("wl_shm"))?;
        let Some(snap) = self.snapshots.get_mut(&snapshot_id) else {
            return Ok(());
        };
        if snap.in_flight.is_some() {
            return Ok(());
        }
        let Some(ref constraints) = snap.constraints else {
            return Ok(());
        };
        let width = constraints.width;
        let height = constraints.height;
        let format = Self::choose_shm_format(&constraints.shm_formats, None)
            .ok_or(PoolError::NoCompatibleFormat)?;
        match &mut snap.pool {
            Some(pool) => pool.resize(width, height, format)?,
            None => snap.pool = Some(ShmBufferPool::new(width, height, format, 1)?),
        }
        let pool = snap.pool.as_mut().ok_or_else(|| {
            CaptureError::CaptureFailed("snapshot buffer pool missing after allocation".to_owned())
        })?;
        let request = FrameRequest {
            session: &snap.session,
            key: FrameDispatchKey::Snapshot(snapshot_id),
            shm: &shm,
            qh,
        };
        snap.in_flight = Some(
            request
                .submit(pool)
                .map_err(|err| CaptureError::CaptureFailed(err.to_owned()))?,
        );
        Ok(())
    }

    fn active_session(&mut self, id: u64) -> Option<(WlShm, &mut ContinuousCaptureSession)> {
        let shm = self.shm.clone()?;
        let session = self.sessions.get_mut(&id).filter(|s| s.active())?;
        Some((shm, session))
    }

    pub(super) fn maybe_schedule_continuous_frame(
        &mut self,
        session_id: u64,
        qh: &QueueHandle<Self>,
    ) {
        let Some((shm, session)) = self.active_session(session_id) else {
            return;
        };
        if session.in_flight.is_some() {
            return;
        }
        let Some(constraints) = session.constraints.as_ref() else {
            return;
        };
        if session.external_buffers {
            let (width, height) = (constraints.width, constraints.height);
            session.in_flight = submit_external_frame(session_id, session, width, height, qh);
            return;
        }
        let Some(pool) =
            constraints.content_pool(&mut session.pool, session.preferred_format, session_id)
        else {
            return;
        };
        let request = FrameRequest {
            session: &session.session,
            key: FrameDispatchKey::Continuous(session_id),
            shm: &shm,
            qh,
        };
        // When all slots are queued in PipeWire, ReleaseSlot kicks capture again.
        session.in_flight = request.submit(pool).ok();
    }

    pub(super) fn maybe_schedule_cursor_frame(&mut self, session_id: u64, qh: &QueueHandle<Self>) {
        let Some((shm, session)) = self.active_session(session_id) else {
            return;
        };
        let Some(cursor) = session.cursor.as_mut().filter(|c| !c.stopped) else {
            return;
        };
        if cursor.in_flight.is_some() {
            return;
        }
        let Some(constraints) = cursor.constraints.as_ref() else {
            return;
        };
        let Some(pool) = constraints.cursor_pool(&mut cursor.pool) else {
            return;
        };
        let request = FrameRequest {
            session: &cursor.inner_session,
            key: FrameDispatchKey::Cursor(session_id),
            shm: &shm,
            qh,
        };
        cursor.in_flight = request.submit(pool).ok();
    }
}

fn submit_external_frame(
    session_id: u64,
    session: &mut ContinuousCaptureSession,
    expected_width: u32,
    expected_height: u32,
    qh: &QueueHandle<CaptureClientState>,
) -> Option<InFlightFrame> {
    while let Some((pool_generation, slot_id)) = session.leased_queue.pop_front() {
        if pool_generation != session.external_pool_generation {
            session.return_slot_unused(pool_generation, slot_id, false);
            continue;
        }
        let Some(wl_buffer) = session.external_slots.get(slot_id) else {
            session.return_slot_unused(pool_generation, slot_id, false);
            continue;
        };
        let Some(meta) = session.external_slot_meta.get(&slot_id).copied() else {
            session.return_slot_unused(pool_generation, slot_id, false);
            continue;
        };
        if meta.width != expected_width || meta.height != expected_height {
            session.return_slot_unused(pool_generation, slot_id, false);
            continue;
        }
        let frame = session
            .session
            .create_frame(qh, FrameDispatchKey::Continuous(session_id));
        frame.attach_buffer(wl_buffer);
        emit_slot_damage_buffer(
            &frame,
            session.slot_damage.get(&slot_id),
            meta.width,
            meta.height,
        );
        frame.capture();
        return Some(InFlightFrame {
            proxy: frame,
            slot: InFlightSlot::External {
                pool_generation,
                slot_id,
            },
            transform: wl_output::Transform::Normal,
            damage: Vec::new(),
            presentation_time_ns: None,
        });
    }
    None
}

fn emit_slot_damage_buffer(
    frame: &ExtImageCopyCaptureFrameV1,
    slot_damage: Option<&SlotDamage>,
    width: u32,
    height: u32,
) {
    match slot_damage {
        None | Some(SlotDamage::UnknownFull) => {
            let w = i32::try_from(width).unwrap_or(i32::MAX);
            let h = i32::try_from(height).unwrap_or(i32::MAX);
            frame.damage_buffer(0, 0, w, h);
        }
        Some(SlotDamage::Rects(rects)) => {
            for rect in rects {
                if rect.width > 0 && rect.height > 0 {
                    frame.damage_buffer(rect.x, rect.y, rect.width, rect.height);
                }
            }
        }
    }
}

impl SessionConstraints {
    fn content_pool<'a>(
        &self,
        pool: &'a mut Option<ShmBufferPool>,
        preferred: Option<PixelFormat>,
        session_id: u64,
    ) -> Option<&'a mut ShmBufferPool> {
        let format = CaptureClientState::choose_shm_format(&self.shm_formats, preferred)?;
        if let Err(err) = self.prepare_pool(pool, format, DEFAULT_POOL_SLOTS) {
            warn!(session_id, error = %err, "failed to prepare capture SHM buffer pool");
            return None;
        }
        pool.as_mut()
    }

    fn cursor_pool<'a>(
        &self,
        pool: &'a mut Option<ShmBufferPool>,
    ) -> Option<&'a mut ShmBufferPool> {
        let format =
            CaptureClientState::choose_shm_format(&self.shm_formats, Some(PixelFormat::Argb8888))?;
        self.prepare_pool(pool, format, 1).ok()?;
        pool.as_mut()
    }

    fn prepare_pool(
        &self,
        pool: &mut Option<ShmBufferPool>,
        format: PixelFormat,
        slots: usize,
    ) -> Result<(), PoolError> {
        let Some(existing) = pool else {
            *pool = Some(ShmBufferPool::new(self.width, self.height, format, slots)?);
            return Ok(());
        };
        let resized =
            existing.geometry().width != self.width || existing.geometry().height != self.height;
        if resized || existing.format() != format {
            existing.resize(self.width, self.height, format)?;
        }
        Ok(())
    }
}

struct FrameRequest<'a> {
    session: &'a ExtImageCopyCaptureSessionV1,
    key: FrameDispatchKey,
    shm: &'a WlShm,
    qh: &'a QueueHandle<CaptureClientState>,
}

impl FrameRequest<'_> {
    fn submit(self, pool: &mut ShmBufferPool) -> Result<InFlightFrame, &'static str> {
        let slot_index = pool
            .acquire_for_capture()
            .ok_or("failed to acquire free snapshot buffer slot")?;
        let slot = pool
            .slot_mut(slot_index)
            .ok_or("acquired snapshot buffer slot was missing")?;
        let geom = slot.geometry();
        let wl_buffer = slot.ensure_wl_buffer(self.shm, self.qh, (), ());
        let frame = self.session.create_frame(self.qh, self.key);
        frame.attach_buffer(&wl_buffer);
        frame.damage_buffer(0, 0, geom.width_i32(), geom.height_i32());
        frame.capture();
        Ok(InFlightFrame {
            proxy: frame,
            slot: InFlightSlot::Pool(slot_index),
            transform: wl_output::Transform::Normal,
            damage: Vec::new(),
            presentation_time_ns: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_reuse_preserves_queued_slots_until_format_changes() {
        let constraints = SessionConstraints {
            width: 17,
            height: 2,
            shm_formats: vec![wl_shm::Format::Argb8888, wl_shm::Format::Xrgb8888],
            dmabuf_device: None,
            dmabuf_formats: vec![],
        };
        let mut content = None;
        let pool = constraints
            .content_pool(&mut content, Some(PixelFormat::Abgr8888), 1)
            .expect("fallback");
        assert_eq!(pool.format(), PixelFormat::Xrgb8888);
        let generation = pool.generation();
        let index = pool.acquire_for_capture().expect("free slot");
        pool.mark_queued_in_pipewire(index).expect("queue");
        let reused = constraints
            .content_pool(&mut content, None, 1)
            .expect("reuse");
        assert_eq!(reused.generation(), generation);
        assert_ne!(reused.acquire_for_capture(), Some(index));
        let changed = constraints
            .content_pool(&mut content, Some(PixelFormat::Argb8888), 1)
            .expect("preferred");
        assert_eq!(changed.generation(), generation + 1);
        assert_eq!(changed.format(), PixelFormat::Argb8888);
        let mut cursor = None;
        let bitmap = constraints.cursor_pool(&mut cursor).expect("cursor");
        assert_eq!(bitmap.len(), 1);
        assert_eq!(bitmap.format(), PixelFormat::Argb8888);
    }
}
