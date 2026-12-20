// SPDX-License-Identifier: MIT

use super::*;
use ext_image_copy_capture_frame_v1::{Error, Request};

// Rejected sessions use only resource-local atomics, never a manager slot.
enum FrameSlot<'a> {
    Stopped(&'a ImageCopyFrameData),
    Live(&'a mut ImageCopyFrame),
}

impl<'a> FrameSlot<'a> {
    fn lookup(
        manager: &'a mut ImageCopyCaptureManager,
        data: &'a ImageCopyFrameData,
    ) -> Option<Self> {
        if data.id.0 == 0 {
            return Some(Self::Stopped(data));
        }
        manager.frames.get_mut(&data.id).map(Self::Live)
    }

    fn captured(&self) -> bool {
        match self {
            Self::Stopped(data) => data.stopped_captured.load(Ordering::Acquire),
            Self::Live(frame) => frame.captured,
        }
    }

    fn attach(&mut self, buffer: WlBuffer) {
        match self {
            Self::Stopped(data) => data.stopped_has_buffer.store(true, Ordering::Release),
            Self::Live(frame) => frame.attached_buffer = Some(buffer),
        }
    }

    fn damage(&mut self, resource: &ExtImageCopyCaptureFrameV1, rect: [i32; 4]) {
        let [x, y, width, height] = rect;
        if !buffer::is_valid_buffer_damage(x, y, width, height) {
            resource.post_error(
                ext_image_copy_capture_frame_v1::Error::InvalidBufferDamage,
                "damage_buffer requires x >= 0, y >= 0, width > 0, height > 0 without overflow",
            );
            return;
        }
        if let Self::Live(frame) = self
            && frame.damage_rects.len() < MAX_FRAME_DAMAGE_RECTS
        {
            frame.damage_rects.push(rect);
        }
    }

    fn capture(
        self,
        resource: &ExtImageCopyCaptureFrameV1,
    ) -> Option<(ImageCopySessionId, bool, WlBuffer)> {
        match self {
            Self::Stopped(data) => {
                if !data.stopped_has_buffer.load(Ordering::Acquire) {
                    no_buffer(resource);
                    return None;
                }
                data.stopped_captured.store(true, Ordering::Release);
                resource.failed(FailureReason::Stopped);
                None
            }
            Self::Live(frame) => {
                let Some(buf) = frame.attached_buffer.clone() else {
                    no_buffer(resource);
                    return None;
                };
                frame.captured = true;
                Some((frame.session_id, frame.session_stopped, buf))
            }
        }
    }
}

fn no_buffer(resource: &ExtImageCopyCaptureFrameV1) {
    resource.post_error(Error::NoBuffer, "capture sent without attach_buffer");
}

fn reject_after_capture(
    slot: &FrameSlot<'_>,
    resource: &ExtImageCopyCaptureFrameV1,
    request: &Request,
) -> bool {
    let message = match request {
        Request::AttachBuffer { .. } => "attach_buffer sent after capture",
        Request::DamageBuffer { .. } => "damage_buffer sent after capture",
        Request::Capture => "capture has already been sent on this frame",
        _ => return false,
    };
    if !slot.captured() {
        return false;
    }
    resource.post_error(Error::AlreadyCaptured, message);
    true
}

pub(super) fn dispatch(
    state: &mut KylverState,
    resource: &ExtImageCopyCaptureFrameV1,
    frame_data: &ImageCopyFrameData,
    request: Request,
) {
    let frame_id = frame_data.id;
    let Some(mut slot) = FrameSlot::lookup(&mut state.image_capture, frame_data) else {
        return;
    };
    if reject_after_capture(&slot, resource, &request) {
        return;
    }
    match request {
        Request::AttachBuffer { buffer } => slot.attach(buffer),
        Request::DamageBuffer {
            x,
            y,
            width,
            height,
        } => slot.damage(resource, [x, y, width, height]),
        Request::Capture => {
            let Some((session_id, stopped, buffer)) = slot.capture(resource) else {
                return;
            };
            let result = check_capture(state, session_id, stopped, &buffer);
            finish_request(state, resource, frame_id, result);
        }
        _ => {}
    }
}

fn finish_request(
    state: &mut KylverState,
    resource: &ExtImageCopyCaptureFrameV1,
    frame_id: ImageCopyFrameId,
    result: Result<bool, FailureReason>,
) {
    match result {
        Ok(is_due_now) => {
            if let Some(frame) = state.image_capture.frames.get_mut(&frame_id) {
                frame.pending_capture = true;
            }
            if is_due_now {
                state.needs_redraw = true;
            }
        }
        Err(reason) => {
            if let Some(frame) = state.image_capture.frames.get_mut(&frame_id) {
                frame.completed = true;
                frame.attached_buffer = None;
            }
            resource.failed(reason);
        }
    }
}

fn check_capture(
    state: &mut KylverState,
    session_id: ImageCopySessionId,
    session_stopped: bool,
    buffer: &WlBuffer,
) -> Result<bool, FailureReason> {
    if session_stopped
        || state
            .image_capture
            .sessions
            .get(&session_id)
            .is_none_or(|s| s.stopped)
    {
        return Err(FailureReason::Stopped);
    }
    if state.core.is_locked() {
        debug!("rejecting ext_image_copy_capture_frame_v1::capture while session is locked");
        return Err(FailureReason::Unknown);
    }
    // Sync live target liveness & resize constraints before parking the frame so a
    // resized output/window emits fresh `buffer_size` + `done` and fails mismatched
    // buffers with `FailureReason::BufferConstraints` immediately.
    state.sync_single_session_constraints(session_id);
    check_session_buffer(state, session_id, buffer)
}

fn check_session_buffer(
    state: &KylverState,
    session_id: ImageCopySessionId,
    buffer: &WlBuffer,
) -> Result<bool, FailureReason> {
    let Some((current_size, current_is_hdr, is_cursor, stopped, is_due_now)) =
        state.image_capture.sessions.get(&session_id).map(|s| {
            (
                s.current_size,
                s.current_is_hdr,
                s.is_cursor(),
                s.stopped,
                s.dirty || !s.has_delivered_frame,
            )
        })
    else {
        return Err(FailureReason::Stopped);
    };
    if stopped {
        return Err(FailureReason::Stopped);
    }
    if let Err(reason) =
        validate_frame_buffer(state, buffer, current_size, !is_cursor, current_is_hdr)
    {
        debug!(
            reason,
            ?current_size,
            "failing ext_image_copy_capture_frame_v1: buffer constraints mismatch"
        );
        return Err(FailureReason::BufferConstraints);
    }
    Ok(is_due_now)
}
