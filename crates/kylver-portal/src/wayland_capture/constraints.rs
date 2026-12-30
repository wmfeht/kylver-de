// SPDX-License-Identifier: MIT

use crate::dmabuf_pool::{decode_dmabuf_dev_t, decode_dmabuf_modifiers};

use super::*;

#[derive(Default)]
pub(super) struct PendingConstraints {
    width: u32,
    height: u32,
    batch_shm_formats: Vec<wl_shm::Format>,
    batch_dmabuf_device: Option<u64>,
    batch_dmabuf_formats: Vec<DmabufFormatOffer>,
    committed_shm_formats: Vec<wl_shm::Format>,
    committed_dmabuf_device: Option<u64>,
    committed_dmabuf_formats: Vec<DmabufFormatOffer>,
}

impl PendingConstraints {
    fn on_buffer_size(&mut self, width: u32, height: u32) {
        self.width = width;
        self.height = height;
    }

    fn on_shm_format(&mut self, format: wl_shm::Format) {
        if !self.batch_shm_formats.contains(&format) {
            self.batch_shm_formats.push(format);
        }
    }

    fn on_dmabuf_device(&mut self, device: Option<u64>) {
        self.batch_dmabuf_device = device;
    }

    fn on_dmabuf_format(&mut self, offer: DmabufFormatOffer) {
        self.batch_dmabuf_formats.push(offer);
    }

    fn commit_done(&mut self) -> SessionConstraints {
        let has_shm = !self.batch_shm_formats.is_empty();
        let has_dmabuf_dev = self.batch_dmabuf_device.is_some();
        let has_dmabuf_fmt = !self.batch_dmabuf_formats.is_empty();
        if has_shm {
            self.committed_shm_formats = std::mem::take(&mut self.batch_shm_formats);
        }
        if has_dmabuf_dev {
            self.committed_dmabuf_device = self.batch_dmabuf_device.take();
        }
        if has_dmabuf_fmt {
            self.committed_dmabuf_formats = std::mem::take(&mut self.batch_dmabuf_formats);
        } else if has_shm {
            // An SHM-only constraint refresh means DMA-BUF capture is no longer offered.
            self.committed_dmabuf_formats.clear();
            if !has_dmabuf_dev {
                self.committed_dmabuf_device = None;
            }
        }
        SessionConstraints {
            width: self.width,
            height: self.height,
            shm_formats: self.committed_shm_formats.clone(),
            dmabuf_device: self.committed_dmabuf_device,
            dmabuf_formats: self.committed_dmabuf_formats.clone(),
        }
    }

    pub(super) fn record_offer(
        &mut self,
        event: ext_image_copy_capture_session_v1::Event,
        key: SessionDispatchKey,
    ) {
        use ext_image_copy_capture_session_v1::Event;
        match event {
            Event::BufferSize { width, height } => self.on_buffer_size(width, height),
            Event::ShmFormat {
                format: WEnum::Value(fmt),
            } => self.on_shm_format(fmt),
            Event::DmabufDevice { device } if !matches!(key, SessionDispatchKey::Cursor(_)) => {
                self.on_dmabuf_device(decode_dmabuf_dev_t(&device))
            }
            Event::DmabufFormat { format, modifiers }
                if !matches!(key, SessionDispatchKey::Cursor(_)) =>
            {
                self.on_dmabuf_format(DmabufFormatOffer {
                    fourcc: format,
                    modifiers: decode_dmabuf_modifiers(&modifiers),
                })
            }
            _ => {}
        }
    }
}

impl CaptureClientState {
    pub(super) fn pending_constraints(
        &mut self,
        key: SessionDispatchKey,
    ) -> Option<&mut PendingConstraints> {
        Some(match key {
            SessionDispatchKey::Snapshot(id) => {
                &mut self.snapshots.get_mut(&id)?.pending_constraints
            }
            SessionDispatchKey::Continuous(id) => {
                &mut self.sessions.get_mut(&id)?.pending_constraints
            }
            SessionDispatchKey::Cursor(id) => {
                &mut self
                    .sessions
                    .get_mut(&id)?
                    .cursor
                    .as_mut()?
                    .pending_constraints
            }
        })
    }

    pub(super) fn constraints_done(&mut self, key: SessionDispatchKey, qh: &QueueHandle<Self>) {
        match key {
            SessionDispatchKey::Snapshot(snapshot_id) => {
                if let Some(snap) = self.snapshots.get_mut(&snapshot_id) {
                    snap.constraints = Some(snap.pending_constraints.commit_done());
                }
                self.schedule_snapshot_frame(snapshot_id, qh);
            }
            SessionDispatchKey::Continuous(session_id) => {
                if let Some(session) = self.sessions.get_mut(&session_id) {
                    let constraints = session.pending_constraints.commit_done();
                    session.constraints = Some(constraints.clone());
                    let _ = session
                        .event_tx
                        .send(CaptureSessionEvent::ConstraintsChanged(constraints));
                }
                self.maybe_schedule_continuous_frame(session_id, qh);
            }
            SessionDispatchKey::Cursor(session_id) => {
                if let Some(session) = self.sessions.get_mut(&session_id)
                    && let Some(ref mut cursor) = session.cursor
                {
                    cursor.constraints = Some(cursor.pending_constraints.commit_done());
                }
                self.maybe_schedule_cursor_frame(session_id, qh);
            }
        }
    }

    pub(super) fn session_stopped(&mut self, key: SessionDispatchKey) {
        match key {
            SessionDispatchKey::Snapshot(snapshot_id) => {
                if let Some(snap) = self.snapshots.remove(&snapshot_id) {
                    snap.finish(Err(CaptureError::CaptureFailed(
                        "capture session stopped before snapshot completed".to_owned(),
                    )));
                }
            }
            SessionDispatchKey::Continuous(session_id) => {
                if let Some(session) = self.sessions.remove(&session_id) {
                    session.destroy(Some(StopReason::CompositorStopped));
                }
            }
            SessionDispatchKey::Cursor(session_id) => {
                if let Some(session) = self.sessions.get_mut(&session_id)
                    && let Some(ref mut cursor) = session.cursor
                {
                    cursor.stopped = true;
                    cursor.retry_deadline = None;
                    cursor.state.visible = false;
                    cursor.state.bitmap_bytes = None;
                    let _ = session
                        .event_tx
                        .send(CaptureSessionEvent::CursorUpdated(cursor.state.clone()));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ext_image_copy_capture_session_v1::Event;

    #[test]
    fn cursor_ignores_dma_offers_but_keeps_shm() {
        for key in [
            SessionDispatchKey::Snapshot(1),
            SessionDispatchKey::Continuous(1),
            SessionDispatchKey::Cursor(1),
        ] {
            let mut pending = PendingConstraints::default();
            pending.record_offer(
                Event::DmabufDevice {
                    device: 7_u64.to_ne_bytes().to_vec(),
                },
                key,
            );
            pending.record_offer(
                Event::DmabufFormat {
                    format: crate::dmabuf_pool::DRM_FORMAT_XRGB8888,
                    modifiers: 5_u64.to_ne_bytes().to_vec(),
                },
                key,
            );
            pending.record_offer(
                Event::ShmFormat {
                    format: WEnum::Value(wl_shm::Format::Argb8888),
                },
                key,
            );
            let offers = pending.commit_done();
            assert_eq!(offers.shm_formats, [wl_shm::Format::Argb8888]);
            if matches!(key, SessionDispatchKey::Cursor(_)) {
                assert_eq!(offers.dmabuf_device, None);
                assert!(offers.dmabuf_formats.is_empty());
            } else {
                assert_eq!(offers.dmabuf_device, Some(7));
                assert_eq!(offers.dmabuf_formats[0].modifiers, [5]);
            }
        }
    }

    #[test]
    fn pending_constraints_handles_reordered_events_and_partial_updates() {
        use wayland_client::protocol::wl_shm;

        use super::PendingConstraints;
        use crate::dmabuf_pool::{DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XRGB8888, DmabufFormatOffer};

        let mut pending = PendingConstraints::default();

        // 1. shm_format and dmabuf events arrive BEFORE buffer_size: all must be retained on done.
        pending.on_shm_format(wl_shm::Format::Argb8888);
        pending.on_shm_format(wl_shm::Format::Xrgb8888);
        pending.on_dmabuf_device(Some(0xe280));
        pending.on_dmabuf_format(DmabufFormatOffer {
            fourcc: DRM_FORMAT_XRGB8888,
            modifiers: vec![DRM_FORMAT_MOD_LINEAR],
        });
        pending.on_buffer_size(1920, 1080);

        let first = pending.commit_done();
        assert_eq!((first.width, first.height), (1920, 1080));
        assert_eq!(
            first.shm_formats,
            vec![wl_shm::Format::Argb8888, wl_shm::Format::Xrgb8888]
        );
        assert_eq!(first.dmabuf_device, Some(0xe280));
        assert_eq!(first.dmabuf_formats.len(), 1);

        // 2. Partial update (only buffer_size + done) preserves previously committed formats
        // without duplicating them.
        pending.on_buffer_size(1280, 720);
        let partial = pending.commit_done();
        assert_eq!((partial.width, partial.height), (1280, 720));
        assert_eq!(
            partial.shm_formats,
            vec![wl_shm::Format::Argb8888, wl_shm::Format::Xrgb8888]
        );
        assert_eq!(partial.dmabuf_device, Some(0xe280));
        assert_eq!(partial.dmabuf_formats.len(), 1);

        // 3. SHM-only refresh replaces format lists cleanly and clears stale DMA-BUF offers/device.
        pending.on_buffer_size(2560, 1440);
        pending.on_shm_format(wl_shm::Format::Xrgb8888);
        pending.on_shm_format(wl_shm::Format::Xrgb8888);
        let full = pending.commit_done();
        assert_eq!((full.width, full.height), (2560, 1440));
        assert_eq!(full.shm_formats, vec![wl_shm::Format::Xrgb8888]);
        assert!(full.dmabuf_formats.is_empty());
        assert_eq!(full.dmabuf_device, None);
    }
}
