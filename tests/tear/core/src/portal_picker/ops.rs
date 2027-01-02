// SPDX-License-Identifier: MIT

use kylver_services::portal_picker::{
    PortalCandidate, PortalPickerDbusError, PortalPickerReply, PortalPickerRequest,
    PortalSourceKind, parse_pick_sources_payload, validate_request_id,
};
use tear_host::Failure;

use super::PickerApp;

pub(super) struct ValidationInput {
    pub req_id: String,
    pub options_json: String,
    pub candidates_json: String,
    pub oversized_candidates: bool,
}

pub(super) struct EnqueueInput {
    pub req_id: String,
    pub allow_monitors: bool,
    pub allow_windows: bool,
    pub multiple: bool,
    pub allow_persist: bool,
}

pub(super) fn check_validation(app: &mut PickerApp, input: &ValidationInput) {
    let valid_id =
        (1..=256).contains(&input.req_id.len()) && !input.req_id.chars().any(char::is_control);
    if validate_request_id(&input.req_id).is_ok() != valid_id {
        app.err = Some((
            "picker-request-id-validation".to_owned(),
            format!(
                "validate_request_id({:?}) disagreed with expected {valid_id}",
                input.req_id
            ),
        ));
        return;
    }

    let cands_payload = build_candidates_payload(input);
    let res = parse_pick_sources_payload(
        input.req_id.clone(),
        "app.test".to_owned(),
        &input.options_json,
        &cands_payload,
    );
    let must_reject = !valid_id || input.oversized_candidates;
    if must_reject && res.is_ok() {
        app.err = Some((
            "picker-payload-invalid-rejected".to_owned(),
            format!("invalid picker payload accepted for id={:?}", input.req_id),
        ));
    }
}

fn build_candidates_payload(input: &ValidationInput) -> String {
    if !input.oversized_candidates {
        return input.candidates_json.clone();
    }
    let many: Vec<PortalCandidate> = (0..260)
        .map(|i| PortalCandidate {
            id: format!("m-{i}"),
            kind: PortalSourceKind::Monitor,
            title: format!("Monitor {i}"),
            subtitle: String::new(),
            app_id: None,
            width: 1920,
            height: 1080,
            thumbnail_path: None,
            icon_name: None,
            icon_path: None,
        })
        .collect();
    serde_json::to_string(&many).unwrap_or_default()
}

fn sample_candidates() -> Vec<PortalCandidate> {
    vec![
        PortalCandidate {
            id: "mon-1".to_owned(),
            kind: PortalSourceKind::Monitor,
            title: "DP-1".to_owned(),
            subtitle: "2560x1440".to_owned(),
            app_id: None,
            width: 2560,
            height: 1440,
            thumbnail_path: None,
            icon_name: None,
            icon_path: None,
        },
        PortalCandidate {
            id: "win-1".to_owned(),
            kind: PortalSourceKind::Window,
            title: "Terminal".to_owned(),
            subtitle: "foot".to_owned(),
            app_id: Some("foot".to_owned()),
            width: 1200,
            height: 800,
            thumbnail_path: None,
            icon_name: None,
            icon_path: None,
        },
        PortalCandidate {
            id: "win-2".to_owned(),
            kind: PortalSourceKind::Window,
            title: "Browser".to_owned(),
            subtitle: "firefox".to_owned(),
            app_id: Some("firefox".to_owned()),
            width: 1600,
            height: 900,
            thumbnail_path: None,
            icon_name: None,
            icon_path: None,
        },
    ]
}

pub(super) fn enqueue(app: &mut PickerApp, input: EnqueueInput) {
    let duplicate = app.picker_queue.iter().any(|id| id == &input.req_id);
    let request = PortalPickerRequest {
        request_id: input.req_id.clone(),
        app_id: "app.screen".to_owned(),
        mode: kylver_services::PortalPickerMode::ScreenCast,
        allow_monitors: input.allow_monitors,
        allow_windows: input.allow_windows,
        multiple: input.multiple,
        allow_persist: input.allow_persist,
        cursor_mode: 1,
        candidates: sample_candidates(),
        wallpaper: None,
        shortcuts: None,
        remote_desktop: None,
        input_capture: None,
    };

    let mut rx = app.picker.enqueue_test_request(request);
    if duplicate {
        if !matches!(
            rx.try_recv(),
            Ok(Err(PortalPickerDbusError::InvalidArgs(_)))
        ) {
            app.err = Some((
                "picker-duplicate-rejected".to_owned(),
                format!(
                    "duplicate request_id {:?} was not rejected with InvalidArgs",
                    input.req_id
                ),
            ));
        }
    } else {
        app.picker_queue.push_back(input.req_id.clone());
        app.picker_rxs.push((input.req_id, rx));
    }
}

pub(super) fn confirm(app: &mut PickerApp, req_id: &str, selected: Vec<String>, persist: bool) {
    let active_before = app.picker.snapshot().active;
    if !app.picker.confirm(req_id, selected, persist) {
        return;
    }
    app.picker_queue.retain(|id| id != req_id);
    let Some(pos) = app.picker_rxs.iter().position(|(id, _)| id == req_id) else {
        return;
    };
    let (_, mut rx) = app.picker_rxs.remove(pos);
    let reply = rx.try_recv();
    app.err = verify_confirm_reply(req_id, active_before.as_ref(), reply).err();
}

fn verify_confirm_reply(
    req_id: &str,
    active_before: Option<&PortalPickerRequest>,
    reply: Result<PortalPickerReply, tokio::sync::oneshot::error::TryRecvError>,
) -> Result<(), (String, String)> {
    let Ok(Ok((true, json_sel, eff_persist))) = reply else {
        return Err((
            "picker-confirm-reply".to_owned(),
            format!("unexpected confirm reply: {reply:?}"),
        ));
    };
    let parsed: Vec<String> = serde_json::from_str(&json_sel).unwrap_or_default();
    if parsed.is_empty() {
        return Err((
            "picker-confirm-nonempty".to_owned(),
            "confirmed picker returned empty selection".to_owned(),
        ));
    }
    let Some(active) = active_before.filter(|r| r.request_id == req_id) else {
        return Ok(());
    };
    if !active.multiple && parsed.len() > 1 {
        return Err((
            "picker-single-select-cap".to_owned(),
            format!("multiple=false returned {} items", parsed.len()),
        ));
    }
    if !active.allow_persist && eff_persist {
        return Err((
            "picker-persist-capped".to_owned(),
            "allow_persist=false returned persist=true".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn cancel(app: &mut PickerApp, req_id: &str) {
    let existed = app.picker_queue.iter().any(|id| id == req_id);
    let cancelled = app.picker.cancel(req_id);
    if cancelled != existed {
        app.err = Some((
            "picker-cancel-return".to_owned(),
            format!("cancel({req_id:?})={cancelled} != existed={existed}"),
        ));
        return;
    }
    if !cancelled {
        return;
    }
    app.picker_queue.retain(|id| id != req_id);
    let Some(pos) = app.picker_rxs.iter().position(|(id, _)| id == req_id) else {
        return;
    };
    let (_, mut rx) = app.picker_rxs.remove(pos);
    let reply = rx.try_recv();
    if !matches!(reply, Ok(Ok((false, ref sel, false))) if sel == "[]") {
        app.err = Some((
            "picker-cancel-reply".to_owned(),
            format!("unexpected cancel reply: {reply:?}"),
        ));
    }
}

pub(super) fn stop(app: &mut PickerApp) {
    app.picker.stop();
    app.picker_queue.clear();
    for (req_id, mut rx) in app.picker_rxs.drain(..) {
        if !matches!(rx.try_recv(), Ok(Err(PortalPickerDbusError::Cancelled(_)))) {
            app.err = Some((
                "picker-stop-cancels-all".to_owned(),
                format!("stop() did not deliver Cancelled for {req_id:?}"),
            ));
            return;
        }
    }
}

pub(super) fn check_invariants(app: &PickerApp) -> Result<(), Failure> {
    let snap = app.picker.snapshot();
    if snap.queue_len != app.picker_queue.len() {
        return Err(Failure::assert(
            "picker-queue-len-matches-model",
            format!(
                "queue_len {} != model {}",
                snap.queue_len,
                app.picker_queue.len()
            ),
        ));
    }
    let active_id = snap.active.as_ref().map(|r| r.request_id.as_str());
    let expected_id = app.picker_queue.front().map(String::as_str);
    if active_id != expected_id {
        return Err(Failure::assert(
            "picker-active-front",
            format!("active {active_id:?} != front {expected_id:?}"),
        ));
    }
    Ok(())
}
