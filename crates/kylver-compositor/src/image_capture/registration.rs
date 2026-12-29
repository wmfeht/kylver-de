// SPDX-License-Identifier: MIT

use super::*;

impl ImageCopySession {
    fn new(
        resource: ExtImageCopyCaptureSessionV1,
        target: CaptureSourceTarget,
        kind: SessionKind,
        current_size: (u32, u32),
        current_is_hdr: bool,
    ) -> Self {
        Self {
            resource,
            target,
            kind,
            current_size,
            current_is_hdr,
            damage: SessionDamage::Full,
            has_delivered_frame: false,
            last_cursor_inside: false,
            last_cursor_rect: None,
            live_frame: None,
            stopped: false,
            resource_destroyed: false,
        }
    }
}

pub(super) fn create_content_session(
    state: &mut KylverState,
    (session_id, session_res): (ImageCopySessionId, ExtImageCopyCaptureSessionV1),
    source: &ExtImageCaptureSourceV1,
    paint_cursors: bool,
) {
    let target = source
        .data::<ImageCaptureSourceData>()
        .map_or(CaptureSourceTarget::Invalid, |d| d.target.clone());

    if state.image_capture.active_session_count() >= MAX_IMAGE_COPY_SESSIONS {
        warn!(
            limit = MAX_IMAGE_COPY_SESSIONS,
            "rejecting ext_image_copy_capture_session_v1: max concurrent sessions reached"
        );
        session_res.stopped();
        return;
    }

    let Some(geom) = resolve_target_geometry(state, &target) else {
        debug!(
            ?target,
            "stopping ext_image_copy_capture_session_v1 immediately: dead/invalid source"
        );
        session_res.stopped();
        return;
    };

    let size = (geom.crop.width, geom.crop.height);
    let allow_hdr = geom.output_is_hdr;
    emit_session_constraints(state, &session_res, size, true, allow_hdr);

    let is_toplevel = matches!(target, CaptureSourceTarget::Toplevel(_));
    state.image_capture.sessions.insert(
        session_id,
        ImageCopySession::new(
            session_res,
            target,
            SessionKind::Content { paint_cursors },
            size,
            allow_hdr,
        ),
    );
    if is_toplevel {
        state.reevaluate_stashed_windows();
        state.sync_x11_hidden_states();
    }
}

pub(super) fn create_cursor_session(
    state: &mut KylverState,
    cursor_id: ImageCopyCursorSessionId,
    cursor_res: ExtImageCopyCaptureCursorSessionV1,
    source: &ExtImageCaptureSourceV1,
) {
    if state.image_capture.active_cursor_session_count() >= MAX_IMAGE_COPY_SESSIONS {
        warn!(
            limit = MAX_IMAGE_COPY_SESSIONS,
            "rejecting ext_image_copy_capture_cursor_session_v1: max concurrent sessions reached"
        );
        return;
    }

    let target = source
        .data::<ImageCaptureSourceData>()
        .map_or(CaptureSourceTarget::Invalid, |d| d.target.clone());
    if resolve_target_geometry(state, &target).is_none() {
        return;
    }

    state.image_capture.cursor_sessions.insert(
        cursor_id,
        ImageCopyCursorSession {
            resource: cursor_res,
            target,
            inner_session_id: None,
            entered: false,
            last_position: None,
            last_hotspot: None,
            stopped: false,
        },
    );

    state.sync_image_copy_cursors();
}

fn reject_cursor_capture(state: &mut KylverState, cursor_data: &ImageCopyCursorSessionData) {
    if let Some(mut cs) = state.image_capture.cursor_sessions.remove(&cursor_data.id) {
        cs.stopped = true;
        if cs.entered && cs.resource.is_alive() {
            cs.resource.leave();
        }
    }
}

pub(super) fn create_cursor_capture(
    state: &mut KylverState,
    cursor_data: &ImageCopyCursorSessionData,
    session_id: ImageCopySessionId,
    session_res: ExtImageCopyCaptureSessionV1,
) {
    let Some((target, cursor_stopped)) = state
        .image_capture
        .cursor_sessions
        .get(&cursor_data.id)
        .map(|cs| (cs.target.clone(), cs.stopped))
    else {
        session_res.stopped();
        return;
    };

    let unavailable = cursor_stopped || resolve_target_geometry(state, &target).is_none();
    if unavailable || state.image_capture.active_session_count() >= MAX_IMAGE_COPY_SESSIONS {
        reject_cursor_capture(state, cursor_data);
        session_res.stopped();
        return;
    }

    let sprite = resolve_current_cursor_sprite(&state.cursor_status)
        .unwrap_or_else(|| fallback_cursor_sprite(CursorIcon::Default));
    let size = (sprite.width.max(1), sprite.height.max(1));
    emit_session_constraints(state, &session_res, size, false, false);

    if let Some(cs) = state.image_capture.cursor_sessions.get_mut(&cursor_data.id) {
        cs.inner_session_id = Some(session_id);
    }
    state.image_capture.sessions.insert(
        session_id,
        ImageCopySession::new(session_res, target, SessionKind::Cursor, size, false),
    );
}
