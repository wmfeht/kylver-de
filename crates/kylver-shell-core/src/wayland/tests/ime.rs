// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn assert_done_edits(done_events: &[WaylandEvent], surface_id: &ObjectId) {
    assert!(matches!(
        &done_events[0],
        WaylandEvent::ImeDeleteSurrounding {
            surface_id: sid,
            before_length: 2,
            after_length: 1,
        } if sid == surface_id
    ));
    assert!(matches!(
        &done_events[1],
        WaylandEvent::ImeCommit {
            surface_id: sid,
            text,
        } if sid == surface_id && text == "日本"
    ));
    assert!(matches!(
        &done_events[2],
        WaylandEvent::ImePreedit {
            surface_id: sid,
            text: Some(t),
            cursor_begin: 0,
            cursor_end: 3,
        } if sid == surface_id && t == "語"
    ));
}

pub(super) fn assert_preedit_cleared(
    h: &mut DispatchHarness,
    ti: &ZwpTextInputV3,
    surface_id: &ObjectId,
) {
    // A second empty done clears active preedit without re-emitting stale delete or commit.
    h.dispatch(ti, zwp_text_input_v3::Event::Done { serial: 0 });
    let clear_events = h.state.drain_events();
    assert_eq!(clear_events.len(), 1);
    assert!(matches!(
        &clear_events[0],
        WaylandEvent::ImePreedit {
            surface_id: sid,
            text: None,
            cursor_begin: 0,
            cursor_end: 0,
        } if sid == surface_id
    ));
}

pub(super) fn check_leave_and_reentry(
    h: &mut DispatchHarness,
    ti: &ZwpTextInputV3,
    surface: wl_surface::WlSurface,
) {
    let surface_id = surface.id();
    // Buffer pending state, then Leave: pending buffers and last-sent sync must reset.
    assert!(h.state.sync_text_input(true, false, Some([10, 20, 2, 18])));
    h.dispatch(
        ti,
        zwp_text_input_v3::Event::CommitString {
            text: Some("stale".to_owned()),
        },
    );
    h.dispatch(
        ti,
        zwp_text_input_v3::Event::Leave {
            surface: surface.clone(),
        },
    );
    let leave_events = h.state.drain_events();
    assert_eq!(leave_events.len(), 1);
    assert!(matches!(
        &leave_events[0],
        WaylandEvent::ImeFocus {
            surface_id: sid,
            entered: false,
        } if *sid == surface_id
    ));

    // Stale done after leave emits nothing; sync while unfocused is a no-op.
    h.dispatch(ti, zwp_text_input_v3::Event::Done { serial: 99 });
    assert!(h.state.drain_events().is_empty());
    assert!(!h.state.sync_text_input(true, false, Some([10, 20, 2, 18])));

    // Re-entering resets last-sent so identical state re-enables cleanly.
    h.dispatch(ti, zwp_text_input_v3::Event::Enter { surface });
    let _ = h.state.drain_events();
    assert!(
        h.state.sync_text_input(true, false, Some([10, 20, 2, 18])),
        "re-entering surface after leave must re-enable text_input"
    );
}

pub(super) fn check_normal_field_and_caret(ti: &mut TextInputV3State) {
    // Enable normal field with negative cursor width/height -> clamped to 0.
    let enable_reqs = ti.plan_sync(PanelImeState {
        enabled: true,
        secure: false,
        cursor_rect: Some([100, 200, -4, -10]),
    });
    assert_eq!(
        enable_reqs,
        vec![
            TextInputRequest::Enable,
            TextInputRequest::SetContentType { secure: false },
            TextInputRequest::SetCursorRectangle {
                x: 100,
                y: 200,
                width: 0,
                height: 0,
            },
            TextInputRequest::Commit { serial: 1 },
        ]
    );
    assert_eq!(ti.commit_serial(), 1);

    // Identical state is deduplicated.
    assert!(
        ti.plan_sync(PanelImeState {
            enabled: true,
            secure: false,
            cursor_rect: Some([100, 200, 0, 0]),
        })
        .is_empty()
    );

    // Caret move in same normal field updates only cursor rectangle (NO re-enable).
    let move_reqs = ti.plan_sync(PanelImeState {
        enabled: true,
        secure: false,
        cursor_rect: Some([116, 200, 2, 18]),
    });
    assert_eq!(
        move_reqs,
        vec![
            TextInputRequest::SetCursorRectangle {
                x: 116,
                y: 200,
                width: 2,
                height: 18,
            },
            TextInputRequest::Commit { serial: 2 },
        ]
    );
}

pub(super) fn check_password_and_blur(ti: &mut TextInputV3State) {
    // Transitioning directly into a password field re-enables with `secure: true`
    // (`ContentHint::SensitiveData` + `ContentPurpose::Password`).
    let password_reqs = ti.plan_sync(PanelImeState {
        enabled: true,
        secure: true,
        cursor_rect: None,
    });
    assert_eq!(
        password_reqs,
        vec![
            TextInputRequest::Enable,
            TextInputRequest::SetContentType { secure: true },
            TextInputRequest::Commit { serial: 3 },
        ]
    );

    // Blurring disables cleanly once, then deduplicates.
    let disable_reqs = ti.plan_sync(PanelImeState::default());
    assert_eq!(
        disable_reqs,
        vec![
            TextInputRequest::Disable,
            TextInputRequest::Commit { serial: 4 },
        ]
    );
    assert!(ti.plan_sync(PanelImeState::default()).is_empty());
}
