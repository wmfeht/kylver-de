// SPDX-License-Identifier: MIT

use super::*;

impl OutputRecord {
    pub(super) fn new(global_id: u32, proxy: WlOutput) -> Self {
        Self {
            global_id,
            proxy,
            xdg_output: None,
            connector_name: String::new(),
            description: String::new(),
            logical_x: 0,
            logical_y: 0,
            logical_width: 0,
            logical_height: 0,
            has_xdg_logical_pos: false,
            has_xdg_logical_size: false,
            mode_width: 0,
            mode_height: 0,
            refresh_mhz: 60_000,
            scale: 1,
            transform: wl_output::Transform::Normal,
        }
    }

    pub(super) fn to_catalog_entry(&self) -> OutputCatalogEntry {
        let scale = self.scale.max(1);
        let (derived_w, derived_h) = match self.transform {
            wl_output::Transform::_90
            | wl_output::Transform::_270
            | wl_output::Transform::Flipped90
            | wl_output::Transform::Flipped270 => {
                (self.mode_height / scale, self.mode_width / scale)
            }
            _ => (self.mode_width / scale, self.mode_height / scale),
        };
        let logical_width = if self.has_xdg_logical_size && self.logical_width > 0 {
            self.logical_width
        } else {
            derived_w
        };
        let logical_height = if self.has_xdg_logical_size && self.logical_height > 0 {
            self.logical_height
        } else {
            derived_h
        };
        let connector_name = if self.connector_name.is_empty() {
            format!("output-{}", self.global_id)
        } else {
            self.connector_name.clone()
        };

        OutputCatalogEntry {
            global_id: self.global_id,
            connector_name,
            description: self.description.clone(),
            logical_x: self.logical_x,
            logical_y: self.logical_y,
            logical_width,
            logical_height,
            mode_width: self.mode_width,
            mode_height: self.mode_height,
            refresh_mhz: self.refresh_mhz,
            scale,
            transform: self.transform,
            wl_output: Some(self.proxy.clone()),
        }
    }

    pub(super) fn destroy(&mut self) {
        if let Some(xdg) = self.xdg_output.take() {
            xdg.destroy();
        }
        if self.proxy.version() >= 3 {
            self.proxy.release();
        }
    }
}

impl SnapshotCapture {
    pub(super) fn finish(mut self, result: Result<CapturedImage, CaptureError>) {
        if let Some(frame) = self.in_flight.take() {
            frame.destroy();
        }
        if let Some(mut pool) = self.pool.take() {
            pool.destroy_wayland();
        }
        self.session.destroy();
        self.source.destroy();
        if let Some(tx) = self.reply_tx.take() {
            let _ = tx.send(result);
        }
    }
}

impl CursorCaptureSubsession {
    pub(super) fn destroy(mut self) {
        if let Some(frame) = self.in_flight.take() {
            frame.destroy();
        }
        if let Some(mut pool) = self.pool.take() {
            pool.destroy_wayland();
        }
        self.inner_session.destroy();
        self.cursor_session.destroy();
    }
}

impl ContinuousCaptureSession {
    pub(super) fn destroy(mut self, reason: Option<StopReason>) {
        self.stopped = true;
        self.retry_deadline = None;
        if let Some(frame) = self.in_flight.take() {
            frame.destroy();
        }
        self.leased_queue.clear();
        self.slot_damage.clear();
        self.external_slot_meta.clear();
        self.external_slots.clear();
        if let Some(mut pool) = self.pool.take() {
            pool.destroy_wayland();
        }
        if let Some(cursor) = self.cursor.take() {
            cursor.destroy();
        }
        self.session.destroy();
        self.source.destroy();
        if let Some(stop_reason) = reason {
            let _ = self.event_tx.send(CaptureSessionEvent::Stopped {
                reason: stop_reason,
            });
        }
    }
}

impl CaptureClientState {
    pub(super) fn new(catalog: Arc<RwLock<CaptureCatalog>>) -> Self {
        Self {
            catalog,
            shm: None,
            dmabuf: None,
            xdg_output_manager: None,
            seat: None,
            pointer: None,
            foreign_list: None,
            output_source_mgr: None,
            toplevel_source_mgr: None,
            capture_mgr: None,
            outputs: HashMap::new(),
            toplevels: Vec::new(),
            snapshots: HashMap::new(),
            sessions: HashMap::new(),
        }
    }

    pub(super) fn publish_output(&self, global_id: u32) {
        if let Some(rec) = self.outputs.get(&global_id) {
            let entry = rec.to_catalog_entry();
            let mut cat = self
                .catalog
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cat.upsert_output(entry);
        }
    }

    pub(super) fn bind_missing_xdg_outputs(&mut self, qh: &QueueHandle<Self>) {
        let Some(ref xdg_mgr) = self.xdg_output_manager else {
            return;
        };
        for (&global_id, rec) in &mut self.outputs {
            if rec.xdg_output.is_none() {
                rec.xdg_output = Some(xdg_mgr.get_xdg_output(&rec.proxy, qh, global_id));
            }
        }
    }

    pub(super) fn create_capture_source(
        &self,
        target: &CaptureTarget,
        qh: &QueueHandle<Self>,
    ) -> Result<ExtImageCaptureSourceV1, CaptureError> {
        match target {
            CaptureTarget::Output(name) => {
                let mgr = self
                    .output_source_mgr
                    .as_ref()
                    .ok_or(CaptureError::MissingGlobal(
                        "ext_output_image_capture_source_manager_v1",
                    ))?;
                let output = self
                    .outputs
                    .values()
                    .find(|rec| rec.to_catalog_entry().connector_name == *name)
                    .map(|rec| &rec.proxy)
                    .ok_or_else(|| CaptureError::TargetNotFound(target.clone()))?;
                Ok(mgr.create_source(output, qh, ()))
            }
            CaptureTarget::Toplevel(identifier) => {
                let mgr = self
                    .toplevel_source_mgr
                    .as_ref()
                    .ok_or(CaptureError::MissingGlobal(
                        "ext_foreign_toplevel_image_capture_source_manager_v1",
                    ))?;
                let handle = self
                    .toplevels
                    .iter()
                    .find(|rec| rec.identifier == *identifier)
                    .map(|rec| &rec.handle)
                    .ok_or_else(|| CaptureError::TargetNotFound(target.clone()))?;
                Ok(mgr.create_source(handle, qh, ()))
            }
        }
    }

    pub(super) fn start_snapshot(&mut self, request: SnapshotRequest, qh: &QueueHandle<Self>) {
        let SnapshotRequest {
            snapshot_id,
            target,
            include_cursor,
            reply_tx,
        } = request;
        self.cancel_snapshot(snapshot_id);
        let Some(ref capture_mgr) = self.capture_mgr else {
            let _ = reply_tx.send(Err(CaptureError::MissingGlobal(
                "ext_image_copy_capture_manager_v1",
            )));
            return;
        };
        if self.shm.is_none() {
            let _ = reply_tx.send(Err(CaptureError::MissingGlobal("wl_shm")));
            return;
        }
        let source = match self.create_capture_source(&target, qh) {
            Ok(src) => src,
            Err(err) => {
                let _ = reply_tx.send(Err(err));
                return;
            }
        };

        let options = if include_cursor {
            CaptureOptions::PaintCursors
        } else {
            CaptureOptions::empty()
        };
        let session = capture_mgr.create_session(
            &source,
            options,
            qh,
            SessionDispatchKey::Snapshot(snapshot_id),
        );

        self.snapshots.insert(
            snapshot_id,
            SnapshotCapture {
                source,
                session,
                pending_constraints: PendingConstraints::default(),
                constraints: None,
                pool: None,
                in_flight: None,
                retries: 0,
                reply_tx: Some(reply_tx),
            },
        );
    }

    pub(super) fn cancel_snapshot(&mut self, snapshot_id: u64) {
        if let Some(snap) = self.snapshots.remove(&snapshot_id) {
            snap.finish(Err(CaptureError::Cancelled));
        }
    }

    pub(super) fn teardown_all(&mut self, reason: StopReason) {
        self.stop_captures(reason);
        self.release_catalog();
        self.release_managers();
    }

    fn stop_captures(&mut self, reason: StopReason) {
        for (_, snap) in self.snapshots.drain() {
            snap.finish(Err(CaptureError::WorkerStopped));
        }
        for (_, session) in self.sessions.drain() {
            session.destroy(Some(reason));
        }
    }

    fn release_catalog(&mut self) {
        for (_, mut out) in self.outputs.drain() {
            out.destroy();
        }
        for rec in self.toplevels.drain(..) {
            rec.handle.destroy();
        }
        if let Some(list) = self.foreign_list.take() {
            list.stop();
        }
        if let Some(pointer) = self.pointer.take()
            && pointer.version() >= 3
        {
            pointer.release();
        }
        if let Some(seat) = self.seat.take()
            && seat.version() >= 5
        {
            seat.release();
        }
    }

    fn release_managers(&mut self) {
        if let Some(mgr) = self.xdg_output_manager.take() {
            mgr.destroy();
        }
        if let Some(mgr) = self.output_source_mgr.take() {
            mgr.destroy();
        }
        if let Some(mgr) = self.toplevel_source_mgr.take() {
            mgr.destroy();
        }
        if let Some(mgr) = self.capture_mgr.take() {
            mgr.destroy();
        }
        if let Some(dmabuf) = self.dmabuf.take() {
            dmabuf.destroy();
        }
    }
}
