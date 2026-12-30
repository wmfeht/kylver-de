// SPDX-License-Identifier: MIT

use super::*;
use kylver_gpu::wgpu;

pub(super) struct RenderPass<'a> {
    pub(super) scene: &'a mut StageBSceneHost,
    pub(super) panel_host: &'a mut MemfdPanelHost,
    pub(super) rendered_output_id: Option<OutputId>,
    pub(super) rendered_output: Option<(&'a wgpu::Texture, wgpu::TextureFormat, (u32, u32))>,
    pub(super) include_software_cursor: bool,
    pub(super) explicit_sync: Option<&'a mut kylver_gpu::ExplicitSyncPool>,
    pub(super) source_surface: Option<kylver_gpu::CaptureSourceSurface<'a>>,
    pub(super) source_pin: Option<CaptureSourcePin>,
    pub(super) pinned_slots: Option<&'a mut OutputSlotPinRegistry>,
}

enum AsyncShmPollOutcome {
    StaleSlot,
    GenerationAhead { mapped_gen: u64 },
    Finished(Result<(), FailureReason>),
}

fn dmabuf_output_pin_available(
    pinned_slots: Option<&OutputSlotPinRegistry>,
    source_pin: Option<&CaptureSourcePin>,
    output_id: OutputId,
) -> bool {
    let Some(registry) = pinned_slots else {
        return true;
    };
    match source_pin.filter(|pin| pin.output_id() == output_id) {
        Some(pin) => registry.can_pin_slot(pin.output_id(), pin.slot_key()),
        None => registry.can_accept_new_pin(output_id),
    }
}

pub(super) struct PendingCopy {
    pub(super) resource: ExtImageCopyCaptureFrameV1,
    pub(super) session_id: ImageCopySessionId,
    pub(super) buffer: WlBuffer,
    kind: SessionKind,
    current_size: (u32, u32),
    current_is_hdr: bool,
    pub(super) geom: ResolvedTargetGeometry,
    pub(super) submitted_damage: SessionDamage,
    pub(super) client_damage_rects: Vec<[i32; 4]>,
    pub(super) has_delivered_frame: bool,
}

impl KylverState {
    pub fn process_headless_image_copy_captures(&mut self) {
        if self.capture_blocked() {
            self.image_capture.abort_all_for_session_lock();
            return;
        }
        self.sync_image_copy_cursors();
        if self.image_capture.frames.is_empty() {
            return;
        }
        self.sync_image_copy_constraints();

        let due_frame_ids = self.collect_due_frame_ids(None, true);
        for frame_id in due_frame_ids {
            self.fulfill_single_headless_frame(frame_id);
        }
    }

    pub(super) fn collect_due_frame_ids(
        &self,
        rendered_output_id: Option<OutputId>,
        process_primary_work: bool,
    ) -> Vec<ImageCopyFrameId> {
        self.collect_due_frame_ids_with_policy(
            rendered_output_id,
            process_primary_work,
            None,
            None,
            None,
        )
    }

    pub(super) fn collect_due_frame_ids_with_policy(
        &self,
        rendered_output_id: Option<OutputId>,
        process_primary_work: bool,
        pinned_slots: Option<&OutputSlotPinRegistry>,
        source_pin: Option<&CaptureSourcePin>,
        skip_outputs: Option<&std::collections::HashSet<OutputId>>,
    ) -> Vec<ImageCopyFrameId> {
        self.image_capture
            .frames
            .iter()
            .filter_map(|(&id, frame)| {
                self.frame_due(
                    frame,
                    rendered_output_id,
                    process_primary_work,
                    pinned_slots,
                    source_pin,
                    skip_outputs,
                )
                .then_some(id)
            })
            .collect()
    }

    fn frame_due(
        &self,
        frame: &ImageCopyFrame,
        rendered_output_id: Option<OutputId>,
        process_primary_work: bool,
        pinned_slots: Option<&OutputSlotPinRegistry>,
        source_pin: Option<&CaptureSourcePin>,
        skip_outputs: Option<&std::collections::HashSet<OutputId>>,
    ) -> bool {
        if !frame.pending_capture || frame.completed || frame.waiting_on_dst_fence {
            return false;
        }
        let Some(session) = self.image_capture.sessions.get(&frame.session_id) else {
            return true;
        };
        if session.stopped {
            return true;
        }
        if !session.damage.is_due(session.has_delivered_frame) {
            return false;
        }
        if !self.matches_render_pass(session, rendered_output_id, process_primary_work) {
            return false;
        }
        self.frame_passes_output_and_pin_gates(
            frame,
            session,
            pinned_slots,
            source_pin,
            skip_outputs,
        )
    }

    fn frame_passes_output_and_pin_gates(
        &self,
        frame: &ImageCopyFrame,
        session: &ImageCopySession,
        pinned_slots: Option<&OutputSlotPinRegistry>,
        source_pin: Option<&CaptureSourcePin>,
        skip_outputs: Option<&std::collections::HashSet<OutputId>>,
    ) -> bool {
        if session.is_cursor() {
            return true;
        }
        let Some(geom) = resolve_target_geometry(self, &session.target) else {
            return true;
        };
        if geom.only_window.is_some() {
            return true;
        }
        if skip_outputs.is_some_and(|skipped| skipped.contains(&geom.output_id)) {
            return false;
        }
        let is_dmabuf = frame
            .attached_buffer
            .as_ref()
            .is_some_and(|buf| get_dmabuf(buf).is_ok());
        !is_dmabuf || dmabuf_output_pin_available(pinned_slots, source_pin, geom.output_id)
    }

    fn matches_render_pass(
        &self,
        session: &ImageCopySession,
        rendered_output_id: Option<OutputId>,
        process_primary_work: bool,
    ) -> bool {
        if process_primary_work {
            return true;
        }
        !session.is_cursor()
            && resolve_target_geometry(self, &session.target)
                .is_some_and(|g| rendered_output_id == Some(g.output_id))
    }

    fn prepare_copy(&mut self, frame_id: ImageCopyFrameId) -> Option<PendingCopy> {
        let (frame_res, session_id, buffer, client_damage_rects) =
            self.take_pending_frame_for_fulfillment(frame_id)?;
        if !frame_res.is_alive() {
            return None;
        }

        let Some((target, kind, current_size, current_is_hdr, stopped)) =
            self.image_capture.sessions.get(&session_id).map(|s| {
                (
                    s.target.clone(),
                    s.kind,
                    s.current_size,
                    s.current_is_hdr,
                    s.stopped,
                )
            })
        else {
            frame_res.failed(FailureReason::Stopped);
            return None;
        };
        if stopped {
            frame_res.failed(FailureReason::Stopped);
            return None;
        }

        let Some(geom) = resolve_target_geometry(self, &target) else {
            self.image_capture.stop_session(session_id);
            frame_res.failed(FailureReason::Stopped);
            return None;
        };

        let (submitted_damage, has_delivered_frame) =
            match self.image_capture.sessions.get_mut(&session_id) {
                Some(session) => (session.damage.take(), session.has_delivered_frame),
                None => (SessionDamage::None, false),
            };

        Some(PendingCopy {
            resource: frame_res,
            session_id,
            buffer,
            kind,
            current_size,
            current_is_hdr,
            geom,
            submitted_damage,
            client_damage_rects,
            has_delivered_frame,
        })
    }

    pub(super) fn fulfill_single_wgpu_frame(
        &mut self,
        frame_id: ImageCopyFrameId,
        pass: &mut RenderPass<'_>,
    ) {
        let Some(copy) = self.prepare_copy(frame_id) else {
            return;
        };
        match copy.kind {
            SessionKind::Cursor => self.copy_to_shm(&copy, false),
            SessionKind::Content { paint_cursors } => self.copy_content(&copy, pass, paint_cursors),
        }
    }

    pub(super) fn submit_single_wgpu_frame_nonblocking(
        &mut self,
        frame_id: ImageCopyFrameId,
        pass: &mut RenderPass<'_>,
    ) {
        let is_shm_content = self.image_capture.frames.get(&frame_id).is_some_and(|f| {
            let is_content = self
                .image_capture
                .sessions
                .get(&f.session_id)
                .is_some_and(|s| !s.is_cursor());
            let is_shm = f
                .attached_buffer
                .as_ref()
                .is_some_and(|buf| get_dmabuf(buf).is_err());
            is_content && is_shm
        });
        if is_shm_content && pass.scene.shm_capture_readback.idle_slot_count() == 0 {
            return;
        }
        let Some(copy) = self.prepare_copy(frame_id) else {
            return;
        };
        match copy.kind {
            SessionKind::Cursor => self.copy_to_shm(&copy, false),
            SessionKind::Content { paint_cursors } => {
                if get_dmabuf(&copy.buffer).is_ok() {
                    if pass.explicit_sync.is_some() {
                        self.enqueue_content_dmabuf_async(frame_id, &copy, pass, paint_cursors);
                    } else {
                        self.copy_content(&copy, pass, paint_cursors);
                    }
                } else {
                    self.enqueue_content_shm_async(frame_id, &copy, pass, paint_cursors);
                }
            }
        }
    }

    fn enqueue_content_shm_async(
        &mut self,
        frame_id: ImageCopyFrameId,
        copy: &PendingCopy,
        pass: &mut RenderPass<'_>,
        paint_cursors: bool,
    ) {
        let geom = &copy.geom;
        let live_size = (geom.crop.width, geom.crop.height);
        if !self.validate_copy(copy, live_size, true, geom.output_is_hdr) {
            return;
        }
        let opts = StageBRenderOptions {
            include_cursor: paint_cursors,
            exclude_capture_ui: true,
            only_window: geom.only_window,
            target_source_key: None,
        };
        let transform = output_transform_to_wl(geom.target_spec.transform);
        let timestamp = presentation_timestamp_for_output(self, geom.output_id);
        let protocol_damage = copy
            .submitted_damage
            .to_protocol_rects(live_size, copy.has_delivered_frame);
        let request = CaptureRequest {
            state: self,
            panel_host: pass.panel_host,
            rendered_output: pass.rendered_output,
            rendered_output_id: pass.rendered_output_id,
            rendered_has_cursor: pass.include_software_cursor,
            target: SceneCaptureTarget {
                spec: geom.target_spec,
                crop: geom.crop,
                options: opts,
            },
        };
        match pass.scene.start_shm_capture_async(request) {
            Ok(Some(ticket)) => {
                self.image_capture
                    .pending_async_shm
                    .push_back(PendingAsyncShmFrame {
                        generation: ticket.generation(),
                        resource: copy.resource.clone(),
                        session_id: copy.session_id,
                        buffer: copy.buffer.clone(),
                        output_id: geom.output_id,
                        size: live_size,
                        is_hdr: geom.output_is_hdr,
                        transform,
                        timestamp,
                        submitted_damage: copy.submitted_damage.clone(),
                        damage_rects: protocol_damage,
                    });
            }
            Ok(None) => {
                self.image_capture
                    .restore_session_damage(copy.session_id, &copy.submitted_damage);
                if let Some(frame) = self.image_capture.frames.get_mut(&frame_id) {
                    frame.pending_capture = true;
                    frame.completed = false;
                    frame.attached_buffer = Some(copy.buffer.clone());
                    frame.damage_rects = copy.client_damage_rects.clone();
                    frame.submitted_damage = SessionDamage::None;
                }
            }
            Err(err) => {
                warn!(error = %err, "non-blocking ext-image-copy-capture SHM enqueue failed");
                self.image_capture
                    .restore_session_damage(copy.session_id, &copy.submitted_damage);
                copy.resource.failed(FailureReason::Unknown);
            }
        }
    }

    fn discard_in_flight_shm_slots(scene: &mut StageBSceneHost, panel_host: &MemfdPanelHost) {
        while scene.shm_capture_readback.in_flight_count() > 0 {
            match scene.poll_shm_capture_ready(panel_host, |_| ()) {
                Ok(Some(())) => {}
                Ok(None) => break,
                Err(err) => {
                    warn!(error = %err, "failed to discard orphaned async SHM capture slot");
                    break;
                }
            }
        }
    }

    fn poll_front_async_shm_frame(
        &mut self,
        scene: &mut StageBSceneHost,
        panel_host: &MemfdPanelHost,
    ) -> bool {
        let Some(front) = self.image_capture.pending_async_shm.front() else {
            return false;
        };
        let buffer = front.buffer.clone();
        let expected_gen = front.generation;
        let frame_alive = front.resource.is_alive();
        let session_live = self
            .image_capture
            .sessions
            .get(&front.session_id)
            .is_some_and(|s| !s.stopped);
        let still_valid = frame_alive
            && session_live
            && validate_frame_buffer(self, &buffer, front.size, true, front.is_hdr).is_ok();
        let poll_res = scene.poll_shm_capture_ready(panel_host, |mapped| {
            if mapped.generation < expected_gen {
                return AsyncShmPollOutcome::StaleSlot;
            }
            if mapped.generation > expected_gen {
                return AsyncShmPollOutcome::GenerationAhead {
                    mapped_gen: mapped.generation,
                };
            }
            if !still_valid {
                return AsyncShmPollOutcome::Finished(Err(FailureReason::BufferConstraints));
            }
            let write_res =
                crate::capture::write_mapped_capture_to_shm(&buffer, &mapped).map_err(|err| {
                    warn!(error = %err, "failed to write async ext-image-copy-capture wl_shm buffer");
                    FailureReason::BufferConstraints
                });
            AsyncShmPollOutcome::Finished(write_res)
        });
        match poll_res {
            Ok(Some(AsyncShmPollOutcome::StaleSlot)) => true,
            Ok(Some(AsyncShmPollOutcome::GenerationAhead { mapped_gen })) => {
                while self
                    .image_capture
                    .pending_async_shm
                    .front()
                    .is_some_and(|p| p.generation <= mapped_gen)
                {
                    if let Some(pending) = self.image_capture.pending_async_shm.pop_front() {
                        self.image_capture
                            .restore_session_damage(pending.session_id, &pending.submitted_damage);
                        if pending.resource.is_alive() {
                            pending.resource.failed(FailureReason::BufferConstraints);
                        }
                    }
                }
                true
            }
            Ok(Some(AsyncShmPollOutcome::Finished(write_res))) => {
                if let Some(pending) = self.image_capture.pending_async_shm.pop_front() {
                    self.finish_async_shm_frame(pending, write_res);
                }
                true
            }
            Ok(None) => false,
            Err(err) => {
                warn!(error = %err, "non-blocking ext-image-copy-capture poll failed");
                if let Some(pending) = self.image_capture.pending_async_shm.pop_front() {
                    self.image_capture
                        .restore_session_damage(pending.session_id, &pending.submitted_damage);
                    if pending.resource.is_alive() {
                        pending.resource.failed(FailureReason::Unknown);
                    }
                }
                false
            }
        }
    }

    pub(super) fn drain_async_shm_frames(
        &mut self,
        scene: &mut StageBSceneHost,
        panel_host: &MemfdPanelHost,
    ) {
        if self.capture_blocked() {
            self.image_capture.abort_all_for_session_lock();
            Self::discard_in_flight_shm_slots(scene, panel_host);
            return;
        }
        while !self.image_capture.pending_async_shm.is_empty()
            || scene.shm_capture_readback.in_flight_count() > 0
        {
            if self.image_capture.pending_async_shm.is_empty() {
                Self::discard_in_flight_shm_slots(scene, panel_host);
                break;
            }
            if !self.poll_front_async_shm_frame(scene, panel_host) {
                break;
            }
        }
    }

    fn finish_async_shm_frame(
        &mut self,
        pending: PendingAsyncShmFrame,
        write_res: Result<(), FailureReason>,
    ) {
        if self.capture_blocked() {
            self.image_capture
                .restore_session_damage(pending.session_id, &pending.submitted_damage);
            if pending.resource.is_alive() {
                pending.resource.failed(FailureReason::Unknown);
            }
            return;
        }
        if !pending.resource.is_alive() {
            self.image_capture
                .restore_session_damage(pending.session_id, &pending.submitted_damage);
            return;
        }
        let session_stopped = self
            .image_capture
            .sessions
            .get(&pending.session_id)
            .is_none_or(|s| s.stopped);
        if session_stopped {
            pending.resource.failed(FailureReason::Stopped);
            return;
        }
        match write_res {
            Ok(()) => {
                let ts = if pending.timestamp.is_zero() {
                    presentation_timestamp_for_output(self, pending.output_id)
                } else {
                    pending.timestamp
                };
                emit_frame_ready(
                    &pending.resource,
                    pending.transform,
                    pending.size,
                    &pending.damage_rects,
                    ts,
                );
                mark_session_delivered(&mut self.image_capture, pending.session_id);
            }
            Err(reason) => {
                self.image_capture
                    .restore_session_damage(pending.session_id, &pending.submitted_damage);
                pending.resource.failed(reason);
            }
        }
    }

    pub(super) fn copy_content(
        &mut self,
        copy: &PendingCopy,
        pass: &mut RenderPass<'_>,
        paint_cursors: bool,
    ) {
        let geom = &copy.geom;
        let live_size = (geom.crop.width, geom.crop.height);
        if !self.validate_copy(copy, live_size, true, geom.output_is_hdr) {
            return;
        }
        let opts = StageBRenderOptions {
            include_cursor: paint_cursors,
            exclude_capture_ui: true,
            only_window: geom.only_window,
            target_source_key: None,
        };
        let wl_transform = output_transform_to_wl(geom.target_spec.transform);
        let ts = presentation_timestamp_for_output(self, geom.output_id);
        let (_write_rects, target_contents) = union_session_and_client_damage(
            &copy.submitted_damage,
            &copy.client_damage_rects,
            live_size,
            copy.has_delivered_frame,
        );
        let request = CaptureRequest {
            state: self,
            panel_host: pass.panel_host,
            rendered_output: pass.rendered_output,
            rendered_output_id: pass.rendered_output_id,
            rendered_has_cursor: pass.include_software_cursor,
            target: SceneCaptureTarget {
                spec: geom.target_spec,
                crop: geom.crop,
                options: opts,
            },
        };

        match copy_rendered(
            pass.scene,
            request,
            &copy.buffer,
            live_size,
            target_contents,
        ) {
            Ok(size) => self.deliver(copy, (wl_transform, size), ts),
            Err(reason) => {
                self.image_capture
                    .restore_session_damage(copy.session_id, &copy.submitted_damage);
                copy.resource.failed(reason);
            }
        }
    }

    fn fulfill_single_headless_frame(&mut self, frame_id: ImageCopyFrameId) {
        let Some(copy) = self.prepare_copy(frame_id) else {
            return;
        };
        if get_dmabuf(&copy.buffer).is_ok() {
            self.image_capture
                .restore_session_damage(copy.session_id, &copy.submitted_damage);
            copy.resource.failed(FailureReason::BufferConstraints);
            return;
        }
        self.copy_to_shm(&copy, true);
    }

    fn copy_to_shm(&mut self, copy: &PendingCopy, headless: bool) {
        let geom = &copy.geom;
        let kind = copy.kind;
        let (live_size, rgba, wl_transform) = match kind {
            SessionKind::Cursor => {
                let spr = resolve_current_cursor_sprite(&self.cursor_status)
                    .unwrap_or_else(|| fallback_cursor_sprite(CursorIcon::Default));
                (
                    (spr.width.max(1), spr.height.max(1)),
                    spr.rgba8_premul,
                    wl_output::Transform::Normal,
                )
            }
            SessionKind::Content { .. } => {
                let sz = (geom.crop.width, geom.crop.height);
                (
                    sz,
                    synthetic_rgba_frame(sz.0, sz.1),
                    output_transform_to_wl(geom.target_spec.transform),
                )
            }
        };

        if !self.validate_copy(copy, live_size, false, false) {
            return;
        }
        match write_rgba_to_shm_argb8888(&copy.buffer, &rgba, live_size.0, live_size.1) {
            Ok(()) => {
                let ts = presentation_timestamp_for_output(self, geom.output_id);
                self.deliver(copy, (wl_transform, live_size), ts);
            }
            Err(err) => {
                if headless {
                    warn!(error = %err, "failed to write headless ext-image-copy-capture wl_shm buffer");
                } else {
                    warn!(error = %err, "failed to copy cursor sprite into ext-image-copy-capture wl_shm buffer");
                }
                self.image_capture
                    .restore_session_damage(copy.session_id, &copy.submitted_damage);
                copy.resource.failed(FailureReason::BufferConstraints);
            }
        }
    }

    pub(super) fn validate_copy(
        &mut self,
        copy: &PendingCopy,
        live_size: (u32, u32),
        allow_dmabuf: bool,
        allow_hdr: bool,
    ) -> bool {
        if live_size != copy.current_size || allow_hdr != copy.current_is_hdr {
            self.sync_single_session_constraints(copy.session_id);
        } else if validate_frame_buffer(self, &copy.buffer, live_size, allow_dmabuf, allow_hdr)
            .is_ok()
        {
            return true;
        }
        self.image_capture
            .restore_session_damage(copy.session_id, &copy.submitted_damage);
        copy.resource.failed(FailureReason::BufferConstraints);
        false
    }

    fn deliver(
        &mut self,
        copy: &PendingCopy,
        (transform, size): (wl_output::Transform, (u32, u32)),
        ts: Duration,
    ) {
        let damage_rects = copy
            .submitted_damage
            .to_protocol_rects(size, copy.has_delivered_frame);
        emit_frame_ready(&copy.resource, transform, size, &damage_rects, ts);
        mark_session_delivered(&mut self.image_capture, copy.session_id);
    }

    fn take_pending_frame_for_fulfillment(
        &mut self,
        frame_id: ImageCopyFrameId,
    ) -> Option<(
        ExtImageCopyCaptureFrameV1,
        ImageCopySessionId,
        WlBuffer,
        Vec<[i32; 4]>,
    )> {
        let frame = self.image_capture.frames.get_mut(&frame_id)?;
        if !frame.pending_capture || frame.completed {
            return None;
        }
        frame.pending_capture = false;
        frame.completed = true;
        let buffer = frame.attached_buffer.take()?;
        let damage_rects = std::mem::take(&mut frame.damage_rects);
        frame.submitted_damage = SessionDamage::None;
        Some((
            frame.resource.clone(),
            frame.session_id,
            buffer,
            damage_rects,
        ))
    }
}

pub(super) fn mark_session_delivered(
    mgr: &mut ImageCopyCaptureManager,
    session_id: ImageCopySessionId,
) {
    if let Some(session) = mgr.sessions.get_mut(&session_id) {
        session.has_delivered_frame = true;
    }
}

fn copy_rendered(
    scene: &mut StageBSceneHost,
    request: CaptureRequest<'_>,
    buffer: &WlBuffer,
    live_size: (u32, u32),
    target_contents: kylver_gpu::CaptureTargetContents,
) -> Result<(u32, u32), FailureReason> {
    if let Ok(dmabuf) = get_dmabuf(buffer) {
        let dst_buffer_id = request.state.client_buffer_id(buffer);
        blit_dmabuf_for_image_copy(scene, request, dmabuf, Some(dst_buffer_id), target_contents)?;
        return Ok(live_size);
    }
    let result = scene
        .capture_region_sync_for_output(request)
        .map_err(|err| {
            warn!(error = %err, "ext-image-copy-capture wgpu capture failed");
            FailureReason::Unknown
        })?;
    write_rgba_to_shm_argb8888(buffer, &result.rgba, result.width, result.height).map_err(
        |err| {
            warn!(error = %err, "failed to write ext-image-copy-capture wl_shm buffer");
            FailureReason::BufferConstraints
        },
    )?;
    Ok((result.width, result.height))
}

fn blit_dmabuf_for_image_copy(
    scene: &mut StageBSceneHost,
    request: CaptureRequest<'_>,
    dmabuf: &Dmabuf,
    dst_buffer_id: Option<kylver_gpu::ClientBufferId>,
    target_contents: kylver_gpu::CaptureTargetContents,
) -> Result<(), FailureReason> {
    let crop = request.target.crop;
    let allow_hdr =
        crate::backend::scene::output_id_is_hdr(request.state, request.target.spec.output_id);
    if validate_dmabuf_constraints(request.state, dmabuf, (crop.width, crop.height), allow_hdr)
        .is_err()
    {
        return Err(FailureReason::BufferConstraints);
    }

    let num_planes = dmabuf.num_planes();
    let mut planes = Vec::with_capacity(num_planes);
    for ((fd, offset), stride) in dmabuf.handles().zip(dmabuf.offsets()).zip(dmabuf.strides()) {
        planes.push(DmabufPlaneDesc { fd, offset, stride });
    }
    if planes.len() != num_planes {
        return Err(FailureReason::BufferConstraints);
    }

    let fmt = dmabuf.format();
    let dst_desc = ScanoutDmabufDesc {
        width: crop.width,
        height: crop.height,
        fourcc: fmt.code as u32,
        modifier: u64::from(fmt.modifier),
        planes: &planes,
    };

    scene
        .capture_dmabuf_for_output_with_id_and_contents(
            request,
            &dst_desc,
            dst_buffer_id,
            target_contents,
        )
        .map(|_report| ())
        .map_err(|err| {
            warn!(error = %err, "ext-image-copy-capture zero-copy DMA-BUF blit failed");
            FailureReason::Unknown
        })
}

pub(super) fn presentation_timestamp_for_output(
    state: &KylverState,
    output_id: OutputId,
) -> Duration {
    // `ext_image_copy_capture_frame_v1::presentation_time` is strictly defined in system monotonic
    // time (`CLOCK_MONOTONIC`). Reuse the recorded hardware VBlank sample whenever the active
    // presentation clock is monotonic, falling back to `CLOCK_MONOTONIC` otherwise.
    if state.presentation_clock_id() == CLOCK_MONOTONIC_ID
        && let Some(sample) = state.last_output_vblank(output_id)
    {
        return sample.timestamp;
    }
    current_clock_duration(CLOCK_MONOTONIC_ID)
}

pub(super) fn emit_frame_ready(
    resource: &ExtImageCopyCaptureFrameV1,
    transform: wl_output::Transform,
    (width, height): (u32, u32),
    damage_rects: &[kylver_gpu::PhysicalRect],
    timestamp: Duration,
) {
    let w_i32 = i32::try_from(width).unwrap_or(i32::MAX);
    let h_i32 = i32::try_from(height).unwrap_or(i32::MAX);
    let secs = timestamp.as_secs();
    let tv_sec_hi = (secs >> 32) as u32;
    let tv_sec_lo = (secs & 0xffff_ffff) as u32;
    let tv_nsec = timestamp.subsec_nanos();

    resource.transform(transform);
    if damage_rects.is_empty() {
        resource.damage(0, 0, w_i32, h_i32);
    } else {
        for rect in damage_rects.iter().take(MAX_CAPTURE_DAMAGE_RECTS) {
            let x = i32::try_from(rect.x).unwrap_or(0);
            let y = i32::try_from(rect.y).unwrap_or(0);
            let w = i32::try_from(rect.width).unwrap_or(w_i32);
            let h = i32::try_from(rect.height).unwrap_or(h_i32);
            if w > 0 && h > 0 {
                resource.damage(x, y, w, h);
            }
        }
    }
    resource.presentation_time(tv_sec_hi, tv_sec_lo, tv_nsec);
    resource.ready();
}
