// SPDX-License-Identifier: MIT

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use kylver_services::ServiceError;
use kylver_services::polkit::{
    DEFAULT_UDISKSCTL_PROGRAM, HelperLine, PolkitAgent, PolkitHelperConfig, PolkitIdentity,
    PolkitPrompt, PolkitPromptKind, PolkitPromptStatus, SubmitOutcome, parse_helper_line,
};
use tokio::sync::oneshot;

use super::invariants::check_reply_matches;
use super::mock_server::{ServerCmd, ServerEvent};
use super::{
    ConnPhase, ConnRecord, FallbackMode, HelperMsg, PendingSubmit, PpsAction, PpsApp, PromptRecord,
    PromptTerminal, ServerTarget, SubmitExpectation, TerminalKind,
};

pub(super) const WAIT_TIMEOUT: Duration = Duration::from_millis(800);
const SETTLE_WINDOW: Duration = Duration::from_millis(15);

pub(super) fn dispatch(app: &mut PpsApp, action: PpsAction) {
    let res = run_action(app, action);
    if let Err(err) = res {
        app.err = Some(err);
    }
}

fn run_action(app: &mut PpsApp, action: PpsAction) -> Result<(), (String, String)> {
    pump_events(app);
    match action {
        PpsAction::EnqueuePolkit { cookie, users } => enqueue_polkit(app, cookie, users),
        PpsAction::EnqueueDriveUnlock { device, label } => enqueue_drive_unlock(app, device, label),
        PpsAction::ServerSend { target, msg } => server_send(app, target, msg),
        PpsAction::ServerSendBatch { msgs } => server_send_batch(app, msgs),
        PpsAction::SubmitStart {
            cookie,
            username,
            secret,
        } => submit_start(app, cookie, username, secret),
        PpsAction::SelectIdentity { cookie, username } => select_identity(app, cookie, username),
        PpsAction::RestartSession { cookie } => restart_session(app, cookie),
        PpsAction::Cancel { cookie } => cancel_one(app, cookie),
        PpsAction::CancelAll => cancel_all(app),
        PpsAction::InvalidSubmitProbe { cookie, username } => {
            invalid_submit_probe(app, cookie, username)
        }
        PpsAction::FallbackProcessProbe { mode } => fallback_process_probe(app, mode),
        PpsAction::HelperLineProbe { line } => helper_line_probe(&line),
        PpsAction::StartingRaceProbe { terminal } => starting_race_probe(app, terminal),
        PpsAction::RestartAndSelectRaceProbe => super::probes::restart_and_select_race_probe(app),
        PpsAction::QueuedSecretEchoOnProbe => super::probes::queued_secret_echo_on_probe(app),
        PpsAction::ClosedWaiterEchoOffProbe => super::probes::closed_waiter_echo_off_probe(app),
        PpsAction::IdentitySwitchStaleSuccessProbe => {
            super::probes::identity_switch_stale_success_probe(app)
        }
        PpsAction::DropSubmitCancelProbe {
            from_awaiting_prompt,
        } => super::probes::drop_submit_cancel_probe(app, from_awaiting_prompt),
        PpsAction::PromptedInfoClearProbe {
            queued_secret,
            send_prompt,
        } => super::probes::prompted_info_clear_probe(app, queued_secret, send_prompt),
        PpsAction::EmptyIdentitiesProbe => super::probes::empty_identities_probe(app),
        PpsAction::OversizedLineProbe { mode } => super::probes::oversized_line_probe(app, mode),
        PpsAction::DrainSubmits => drain_expected_submits(app, None),
    }
}

pub(super) fn fail(name: &str, msg: impl Into<String>) -> (String, String) {
    (name.to_owned(), msg.into())
}

fn record_event(app: &mut PpsApp, ev: ServerEvent) {
    match ev {
        ServerEvent::Connected {
            conn_id,
            username,
            cookie,
            cmd_tx,
        } => {
            let opened_for_front = app.prompts.get(&cookie).is_some_and(|p| p.auto_started);
            app.conns.insert(
                conn_id,
                ConnRecord {
                    id: conn_id,
                    username,
                    cookie,
                    opened_for_front,
                    explicit_submit: false,
                    responses: Vec::new(),
                    closed_by_agent: false,
                    terminal_sent: None,
                    stale: false,
                    phase: ConnPhase::Starting,
                    last_info: None,
                    last_error: None,
                    last_prompt: None,
                    had_prompt: false,
                    cmd_tx: Some(cmd_tx),
                },
            );
        }
        ServerEvent::Response { conn_id, line } => {
            if let Some(conn) = app.conns.get_mut(&conn_id) {
                conn.responses.push(line);
            }
        }
        ServerEvent::Closed { conn_id } => {
            if let Some(conn) = app.conns.get_mut(&conn_id) {
                conn.closed_by_agent = true;
                conn.cmd_tx = None;
            }
        }
        ServerEvent::WriteFailed { conn_id } => {
            if let Some(conn) = app.conns.get_mut(&conn_id) {
                conn.cmd_tx = None;
            }
        }
    }
}

fn pump_events(app: &mut PpsApp) {
    while let Ok(ev) = app.event_rx.try_recv() {
        record_event(app, ev);
    }
}

fn wait_for_event(
    app: &mut PpsApp,
    label: &str,
    mut pred: impl FnMut(&PpsApp) -> bool,
) -> Result<(), (String, String)> {
    pump_events(app);
    if pred(app) {
        return Ok(());
    }
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Err(fail(label, "timed out waiting for mock server event"));
        }
        let rem = deadline - now;
        let ev = app
            .rt
            .block_on(async { tokio::time::timeout(rem, app.event_rx.recv()).await });
        match ev {
            Ok(Some(ev)) => {
                record_event(app, ev);
                pump_events(app);
                if pred(app) {
                    return Ok(());
                }
            }
            _ => return Err(fail(label, "mock server event channel closed or timed out")),
        }
    }
}

fn wait_for_snapshot(
    app: &mut PpsApp,
    label: &str,
    pred: impl Fn(&kylver_services::polkit::PolkitSnapshot) -> bool,
) -> Result<(), (String, String)> {
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    loop {
        pump_events(app);
        let snap = app.agent.snapshot();
        if pred(&snap) {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(fail(
                label,
                format!("timed out waiting for snapshot condition; snap={snap:?}"),
            ));
        }
        app.rt
            .block_on(async { tokio::time::sleep(Duration::from_millis(2)).await });
    }
}

fn settle_pause(app: &mut PpsApp) {
    app.rt
        .block_on(async { tokio::time::sleep(SETTLE_WINDOW).await });
    pump_events(app);
}

fn wait_new_conn_for(
    app: &mut PpsApp,
    cookie: &str,
    username: &str,
    min_conn_id: u64,
    phase: ConnPhase,
    opened_for_front: bool,
    explicit_submit: bool,
) -> Result<u64, (String, String)> {
    let mut found = None;
    wait_for_event(app, "pps-conn-open", |a| {
        if let Some(id) = a
            .conns
            .values()
            .find(|c| c.id > min_conn_id && c.cookie == cookie && c.username == username)
            .map(|c| c.id)
        {
            found = Some(id);
            true
        } else {
            false
        }
    })?;
    let conn_id = found.expect("found conn_id");
    if let Some(conn) = app.conns.get_mut(&conn_id) {
        conn.phase = phase;
        conn.opened_for_front = opened_for_front;
        conn.explicit_submit = explicit_submit;
    }
    app.active_conn_by_cookie.insert(cookie.to_owned(), conn_id);
    Ok(conn_id)
}

fn max_conn_id(app: &PpsApp) -> u64 {
    app.conns.keys().next_back().copied().unwrap_or(0)
}

fn retire_active_conn(app: &mut PpsApp, cookie: &str) -> Option<u64> {
    let old_id = app.active_conn_by_cookie.remove(cookie)?;
    if let Some(conn) = app.conns.get_mut(&old_id) {
        conn.stale = true;
        conn.phase = ConnPhase::Finished;
    }
    app.stale_conn_ids.push(old_id);
    for sub in &mut app.pending_submits {
        if sub.conn_id == Some(old_id) && matches!(sub.expected, SubmitExpectation::Pending) {
            sub.expected = SubmitExpectation::Cancelled;
        }
    }
    Some(old_id)
}

fn wait_conn_closed(app: &mut PpsApp, conn_id: u64) -> Result<(), (String, String)> {
    wait_for_event(app, "pps-conn-closed", |a| {
        a.conns.get(&conn_id).is_some_and(|c| c.closed_by_agent)
    })
}

fn enqueue_polkit(
    app: &mut PpsApp,
    cookie: String,
    users: Vec<String>,
) -> Result<(), (String, String)> {
    let before = app.agent.snapshot();
    let already_queued = before.queue.iter().any(|p| p.cookie == cookie);
    let ids: Vec<PolkitIdentity> = users
        .iter()
        .enumerate()
        .map(|(i, u)| PolkitIdentity {
            kind: "unix-user".to_owned(),
            uid: Some(1000 + i as u32),
            username: u.clone(),
        })
        .collect();
    let mut rx = app.agent.enqueue_test_prompt(
        cookie.clone(),
        "org.freedesktop.policykit.exec",
        "Authenticate",
        "security-high",
        ids,
    );
    if already_queued {
        if !matches!(
            rx.try_recv(),
            Ok(Err(kylver_services::polkit::PolkitDbusError::Failed(_)))
        ) {
            return Err(fail(
                "pps-duplicate-cookie-rejected",
                format!("duplicate cookie {cookie:?} did not return Failed"),
            ));
        }
        return Ok(());
    }

    let snap = app.agent.snapshot();
    let Some(prompt) = snap.queue.iter().find(|p| p.cookie == cookie) else {
        return Err(fail(
            "pps-enqueue-missing",
            format!("newly enqueued cookie {cookie:?} missing from snapshot"),
        ));
    };
    let is_front = snap.queue.first().is_some_and(|p| p.cookie == cookie);
    let selected = prompt.selected_identity.clone();
    let min_id = max_conn_id(app);
    app.prompts.insert(
        cookie.clone(),
        PromptRecord {
            kind_is_polkit: true,
            identities: users,
            expected_selected: selected.clone(),
            reply_rx: Some(rx),
            expected_terminal: None,
            resolved: false,
            auto_started: is_front,
        },
    );

    if is_front {
        let _conn_id = wait_new_conn_for(
            app,
            &cookie,
            &selected,
            min_id,
            ConnPhase::Starting,
            true,
            false,
        )?;
        wait_for_snapshot(app, "pps-front-session-active", |s| {
            s.queue.first().is_some_and(|p| {
                p.cookie == cookie
                    && p.session_active
                    && p.status == PolkitPromptStatus::Authenticating
            })
        })?;
    } else {
        settle_pause(app);
        if app
            .conns
            .values()
            .any(|c| c.id > min_id && c.cookie == cookie)
        {
            return Err(fail(
                "pps-queued-auto-started",
                format!("queued non-front prompt {cookie:?} opened a helper session early"),
            ));
        }
    }
    Ok(())
}

fn enqueue_drive_unlock(
    app: &mut PpsApp,
    device: String,
    label: String,
) -> Result<(), (String, String)> {
    let min_id = max_conn_id(app);
    let cookie = app
        .agent
        .unlock_drive(device, label)
        .map_err(|e| fail("pps-drive-unlock", format!("{e}")))?;
    app.prompts.entry(cookie.clone()).or_insert(PromptRecord {
        kind_is_polkit: false,
        identities: Vec::new(),
        expected_selected: String::new(),
        reply_rx: None,
        expected_terminal: None,
        resolved: false,
        auto_started: false,
    });
    settle_pause(app);
    if app
        .conns
        .values()
        .any(|c| c.id > min_id && c.cookie == cookie)
    {
        return Err(fail(
            "pps-drive-opened-helper",
            format!("drive unlock {cookie:?} opened polkit helper socket"),
        ));
    }
    Ok(())
}

fn format_msg(msg: &HelperMsg) -> Option<Vec<u8>> {
    match msg {
        HelperMsg::Info(s) => Some(format!("PAM_TEXT_INFO {s}\n").into_bytes()),
        HelperMsg::Error(s) => Some(format!("PAM_ERROR_MSG {s}\n").into_bytes()),
        HelperMsg::EmptyInfo => Some(b"PAM_TEXT_INFO \n".to_vec()),
        HelperMsg::EmptyError => Some(b"PAM_ERROR_MSG \n".to_vec()),
        HelperMsg::PromptOff(s) => Some(format!("PAM_PROMPT_ECHO_OFF {s}\n").into_bytes()),
        HelperMsg::PromptOn(s) => Some(format!("PAM_PROMPT_ECHO_ON {s}\n").into_bytes()),
        HelperMsg::Unknown(s) => Some(format!("{s}\n").into_bytes()),
        HelperMsg::Success => Some(b"SUCCESS\n".to_vec()),
        HelperMsg::Failure => Some(b"FAILURE\n".to_vec()),
        HelperMsg::CloseEof => None,
    }
}

fn send_cmd_to_conn(app: &mut PpsApp, conn_id: u64, msg: &HelperMsg) -> bool {
    let Some(tx) = app.conns.get(&conn_id).and_then(|c| c.cmd_tx.clone()) else {
        return false;
    };
    let cmd = match format_msg(msg) {
        Some(bytes) => ServerCmd::Write(bytes),
        None => ServerCmd::ShutdownWrite,
    };
    tx.send(cmd).is_ok()
}

fn resolve_target_conn(app: &PpsApp, target: &ServerTarget) -> Option<u64> {
    match target {
        ServerTarget::Front => {
            let front = app.agent.snapshot().queue.into_iter().next()?;
            app.active_conn_by_cookie.get(&front.cookie).copied()
        }
        ServerTarget::Cookie(c) => app.active_conn_by_cookie.get(c).copied(),
        ServerTarget::LastStale => app.stale_conn_ids.last().copied(),
    }
}

#[derive(Clone, Copy)]
struct SendCtx {
    was_front: bool,
    min_id: u64,
}

struct FinishSpec<'a> {
    cookie: &'a str,
    term: TerminalKind,
    last_error: Option<String>,
    last_info: Option<String>,
    had_prompt: bool,
    ctx: SendCtx,
}

fn capture_send_context(app: &PpsApp, conn_id: u64) -> SendCtx {
    let conn_cookie = app.conns.get(&conn_id).map(|c| c.cookie.as_str());
    let was_front = app
        .agent
        .snapshot()
        .queue
        .first()
        .is_some_and(|p| conn_cookie == Some(p.cookie.as_str()));
    SendCtx {
        was_front,
        min_id: max_conn_id(app),
    }
}

fn server_send(
    app: &mut PpsApp,
    target: ServerTarget,
    msg: HelperMsg,
) -> Result<(), (String, String)> {
    let Some(conn_id) = resolve_target_conn(app, &target) else {
        return Ok(());
    };
    let is_stale = app.conns.get(&conn_id).is_none_or(|c| c.stale);
    if is_stale {
        return send_to_stale_conn(app, conn_id, &msg);
    }
    let ctx = capture_send_context(app, conn_id);
    if !send_cmd_to_conn(app, conn_id, &msg) {
        return Ok(());
    }
    apply_live_server_effect(app, conn_id, &[msg], ctx)
}

fn server_send_batch(app: &mut PpsApp, msgs: Vec<HelperMsg>) -> Result<(), (String, String)> {
    let Some(conn_id) = resolve_target_conn(app, &ServerTarget::Front) else {
        return Ok(());
    };
    if app.conns.get(&conn_id).is_none_or(|c| c.stale) {
        return Ok(());
    }
    let mut payload = Vec::new();
    for msg in &msgs {
        if let Some(bytes) = format_msg(msg) {
            payload.extend_from_slice(&bytes);
        }
    }
    let Some(tx) = app.conns.get(&conn_id).and_then(|c| c.cmd_tx.clone()) else {
        return Ok(());
    };
    let ctx = capture_send_context(app, conn_id);
    if tx.send(ServerCmd::Write(payload)).is_err() {
        return Ok(());
    }
    apply_live_server_effect(app, conn_id, &msgs, ctx)
}

fn send_to_stale_conn(
    app: &mut PpsApp,
    conn_id: u64,
    msg: &HelperMsg,
) -> Result<(), (String, String)> {
    let before = app.agent.snapshot().active;
    let _ = send_cmd_to_conn(app, conn_id, msg);
    settle_pause(app);
    let after = app.agent.snapshot().active;
    if before != after {
        return Err(fail(
            "pps-stale-conn-mutated-state",
            format!(
                "stale conn {conn_id} with {msg:?} changed active prompt: before={before:?} after={after:?}"
            ),
        ));
    }
    Ok(())
}

fn apply_live_server_effect(
    app: &mut PpsApp,
    conn_id: u64,
    msgs: &[HelperMsg],
    ctx: SendCtx,
) -> Result<(), (String, String)> {
    let (cookie, prev_info, prev_error, prev_phase, prev_resp_len, prev_had_prompt) = {
        let Some(conn) = app.conns.get(&conn_id) else {
            return Ok(());
        };
        (
            conn.cookie.clone(),
            conn.last_info.clone(),
            conn.last_error.clone(),
            conn.phase,
            conn.responses.len(),
            conn.had_prompt,
        )
    };
    let mut info = prev_info;
    let mut err = prev_error;
    let mut phase = prev_phase;
    let mut had_prompt = prev_had_prompt;
    let mut expected_resp_len = prev_resp_len;
    let mut prompt_seen: Option<(String, bool)> = None;
    let mut prompt_consumed_queued = false;
    let mut queued_rejected_echo_on = false;
    let mut terminal: Option<TerminalKind> = None;

    for msg in msgs {
        match msg {
            HelperMsg::Info(s) if !s.is_empty() => info = Some(s.clone()),
            HelperMsg::Error(s) if !s.is_empty() => err = Some(s.clone()),
            HelperMsg::PromptOff(s) | HelperMsg::PromptOn(s) => {
                let text = s.trim().to_owned();
                let echo_on = matches!(msg, HelperMsg::PromptOn(_));
                had_prompt = true;
                if phase == ConnPhase::QueuedSecret && !echo_on {
                    expected_resp_len += 1;
                    err = None;
                    phase = ConnPhase::WaitingReply;
                    prompt_consumed_queued = true;
                } else {
                    if phase == ConnPhase::QueuedSecret && echo_on {
                        queued_rejected_echo_on = true;
                    }
                    prompt_seen = Some((text, echo_on));
                    phase = ConnPhase::AwaitingPrompt;
                }
            }
            HelperMsg::Success => terminal = Some(TerminalKind::Success),
            HelperMsg::Failure => terminal = Some(TerminalKind::Failure),
            HelperMsg::CloseEof => terminal = Some(TerminalKind::Eof),
            HelperMsg::EmptyInfo
            | HelperMsg::EmptyError
            | HelperMsg::Unknown(_)
            | HelperMsg::Info(_)
            | HelperMsg::Error(_) => {}
        }
    }

    if let Some(conn) = app.conns.get_mut(&conn_id) {
        conn.last_info = info.clone();
        conn.last_error = err.clone();
        conn.phase = phase;
        conn.had_prompt = had_prompt;
        if let Some(p) = &prompt_seen {
            conn.last_prompt = Some(p.clone());
        }
    }

    if let Some(term) = terminal {
        return finish_live_conn(
            app,
            conn_id,
            FinishSpec {
                cookie: &cookie,
                term,
                last_error: err,
                last_info: info,
                had_prompt,
                ctx,
            },
        );
    }

    if prompt_consumed_queued {
        let queued_secret = app
            .pending_submits
            .iter()
            .rev()
            .find(|s| {
                s.conn_id == Some(conn_id) && matches!(s.expected, SubmitExpectation::Pending)
            })
            .map(|s| s.secret.clone());
        wait_for_event(app, "pps-queued-secret-written", |a| {
            a.conns
                .get(&conn_id)
                .is_some_and(|c| c.responses.len() >= expected_resp_len)
        })?;
        if let Some(expected_secret) = queued_secret {
            let actual = app
                .conns
                .get(&conn_id)
                .and_then(|c| c.responses.get(expected_resp_len - 1));
            if actual != Some(&expected_secret) {
                return Err(fail(
                    "pps-queued-secret-mismatch",
                    format!("expected queued secret {expected_secret:?}, got {actual:?}"),
                ));
            }
        }
        wait_for_snapshot(app, "pps-queued-secret-authenticating", |s| {
            s.queue
                .iter()
                .find(|p| p.cookie == cookie)
                .is_some_and(|p| {
                    p.status == PolkitPromptStatus::Authenticating && p.error_message.is_none()
                })
        })?;
        return Ok(());
    }

    if let Some((text, echo_on)) = prompt_seen {
        for sub in &mut app.pending_submits {
            if sub.conn_id == Some(conn_id) && matches!(sub.expected, SubmitExpectation::Pending) {
                sub.expected = SubmitExpectation::NeedsInput {
                    prompt_text: text.clone(),
                    echo_on,
                    info_message: info.clone(),
                    error_message: err.clone(),
                };
            }
        }
        let info_ref = info.clone();
        let err_ref = err.clone();
        wait_for_snapshot(app, "pps-prompt-visible", |s| {
            s.queue
                .iter()
                .find(|p| p.cookie == cookie)
                .is_some_and(|p| {
                    p.status == PolkitPromptStatus::AwaitingInput
                        && p.prompt_text.as_deref() == Some(text.as_str())
                        && p.echo_on == echo_on
                        && p.info_message == info_ref
                        && p.error_message == err_ref
                        && p.session_active
                })
        })?;
        drain_expected_submits(app, Some(conn_id))?;
        if queued_rejected_echo_on {
            settle_pause(app);
            let actual_len = app.conns.get(&conn_id).map_or(0, |c| c.responses.len());
            if actual_len > prev_resp_len {
                return Err(fail(
                    "pps-queued-secret-sent-on-echo-on",
                    format!(
                        "queued secret was sent on PAM_PROMPT_ECHO_ON on conn {conn_id}: prev={prev_resp_len} actual={actual_len}"
                    ),
                ));
            }
        }
        return Ok(());
    }

    let info_changed = msgs
        .iter()
        .any(|m| matches!(m, HelperMsg::Info(s) if !s.is_empty()));
    let err_changed = msgs
        .iter()
        .any(|m| matches!(m, HelperMsg::Error(s) if !s.is_empty()));
    if info_changed || err_changed {
        let info_ref = info;
        let err_ref = err;
        wait_for_snapshot(app, "pps-info-or-error-visible", |s| {
            s.queue
                .iter()
                .find(|p| p.cookie == cookie)
                .is_some_and(|p| p.info_message == info_ref && p.error_message == err_ref)
        })?;
    } else {
        let before = find_prompt(&app.agent.snapshot().queue, &cookie);
        settle_pause(app);
        let after = find_prompt(&app.agent.snapshot().queue, &cookie);
        if before != after {
            return Err(fail(
                "pps-noise-line-mutated-state",
                format!(
                    "noise/empty message {msgs:?} changed prompt: before={before:?} after={after:?}"
                ),
            ));
        }
    }
    Ok(())
}

fn find_prompt(queue: &[PolkitPrompt], cookie: &str) -> Option<PolkitPrompt> {
    queue.iter().find(|p| p.cookie == cookie).cloned()
}

fn finish_live_conn(
    app: &mut PpsApp,
    conn_id: u64,
    spec: FinishSpec<'_>,
) -> Result<(), (String, String)> {
    let FinishSpec {
        cookie,
        term,
        last_error,
        last_info,
        had_prompt,
        ctx: SendCtx { was_front, min_id },
    } = spec;
    app.active_conn_by_cookie.remove(cookie);
    if let Some(conn) = app.conns.get_mut(&conn_id) {
        conn.terminal_sent = Some(term);
        conn.phase = ConnPhase::Finished;
        conn.stale = true;
    }
    app.stale_conn_ids.push(conn_id);

    match term {
        TerminalKind::Success => {
            if let Some(rec) = app.prompts.get_mut(cookie) {
                rec.expected_terminal = Some(PromptTerminal::Succeeded);
            }
            for sub in &mut app.pending_submits {
                if sub.conn_id == Some(conn_id)
                    && matches!(sub.expected, SubmitExpectation::Pending)
                {
                    sub.expected = SubmitExpectation::Succeeded;
                }
            }
            wait_for_snapshot(app, "pps-success-removed", |s| {
                !s.queue.iter().any(|p| p.cookie == cookie)
            })?;
            verify_prompt_reply(app, cookie, PromptTerminal::Succeeded)?;
            drain_expected_submits(app, Some(conn_id))?;
            if was_front {
                wait_promoted_front_if_needed(app, min_id)?;
            }
            Ok(())
        }
        TerminalKind::Failure | TerminalKind::Eof => {
            let expected_msg = last_error.unwrap_or_else(|| "Authentication failed".to_owned());
            let expected_info = if had_prompt { None } else { last_info };
            for sub in &mut app.pending_submits {
                if sub.conn_id == Some(conn_id)
                    && matches!(sub.expected, SubmitExpectation::Pending)
                {
                    sub.expected = SubmitExpectation::Failed(expected_msg.clone());
                }
            }
            let msg_ref = expected_msg.clone();
            wait_for_snapshot(app, "pps-failure-state", |s| {
                s.queue
                    .iter()
                    .find(|p| p.cookie == cookie)
                    .is_some_and(|p| {
                        p.status == PolkitPromptStatus::Error(msg_ref.clone())
                            && !p.session_active
                            && p.prompt_text.is_none()
                            && !p.echo_on
                            && p.error_message.is_none()
                            && p.info_message == expected_info
                    })
            })?;
            drain_expected_submits(app, Some(conn_id))?;
            settle_pause(app);
            if app
                .conns
                .values()
                .any(|c| c.id > min_id && c.cookie == cookie)
            {
                return Err(fail(
                    "pps-failed-prompt-auto-restarted",
                    format!("failed prompt {cookie:?} auto-restarted a new helper session"),
                ));
            }
            Ok(())
        }
    }
}

fn wait_promoted_front_if_needed(app: &mut PpsApp, min_id: u64) -> Result<(), (String, String)> {
    let next_front = app
        .agent
        .snapshot()
        .queue
        .first()
        .filter(|p| matches!(p.kind, PolkitPromptKind::Polkit))
        .map(|p| (p.cookie.clone(), p.selected_identity.clone()));
    let Some((next_cookie, next_user)) = next_front else {
        return Ok(());
    };
    if app.active_conn_by_cookie.contains_key(&next_cookie) {
        return Ok(());
    }
    if let Some(rec) = app.prompts.get_mut(&next_cookie) {
        rec.auto_started = true;
    }
    let _ = wait_new_conn_for(
        app,
        &next_cookie,
        &next_user,
        min_id,
        ConnPhase::Starting,
        true,
        false,
    )?;
    Ok(())
}

fn verify_prompt_reply(
    app: &mut PpsApp,
    cookie: &str,
    term: PromptTerminal,
) -> Result<(), (String, String)> {
    let Some(rx) = app.prompts.get_mut(cookie).and_then(|r| r.reply_rx.take()) else {
        return Ok(());
    };
    let reply = app
        .rt
        .block_on(async { tokio::time::timeout(WAIT_TIMEOUT, rx).await })
        .map_err(|_| {
            fail(
                "pps-reply-timeout",
                format!("timed out waiting for reply on {cookie:?}"),
            )
        })?;
    check_reply_matches(cookie, term, reply)?;
    if let Some(rec) = app.prompts.get_mut(cookie) {
        rec.resolved = true;
    }
    Ok(())
}

fn spawn_submit(app: &mut PpsApp, cookie: &str, username: &str, secret: &str) -> PendingSubmit {
    let id = app.next_submit_id;
    app.next_submit_id += 1;
    let (tx, rx) = oneshot::channel();
    let agent = Arc::clone(&app.agent);
    let c = cookie.to_owned();
    let u = username.to_owned();
    let pw = secret.to_owned();
    app.rt.spawn(async move {
        let res = agent.submit(&c, &u, pw).await;
        let _ = tx.send(res);
    });
    PendingSubmit {
        id,
        cookie: cookie.to_owned(),
        secret: secret.to_owned(),
        conn_id: None,
        queued_while_starting: false,
        expected: SubmitExpectation::Pending,
        rx,
    }
}

fn submit_start(
    app: &mut PpsApp,
    cookie: String,
    username: String,
    secret: String,
) -> Result<(), (String, String)> {
    let snap = app.agent.snapshot();
    let Some(pos) = snap.queue.iter().position(|p| p.cookie == cookie) else {
        return invalid_submit_probe(app, cookie, username);
    };
    let prompt = &snap.queue[pos];
    if !matches!(prompt.kind, PolkitPromptKind::Polkit)
        || !prompt.identities.iter().any(|id| id.username == username)
    {
        return invalid_submit_probe(app, cookie, username);
    }

    let existing = app
        .active_conn_by_cookie
        .get(&cookie)
        .copied()
        .and_then(|id| {
            app.conns
                .get(&id)
                .map(|c| (id, c.username.clone(), c.phase, c.responses.len()))
        });

    if let Some((conn_id, conn_user, phase, resp_len)) = existing
        && conn_user == username
    {
        match phase {
            ConnPhase::AwaitingPrompt => {
                let min_id = max_conn_id(app);
                let mut sub = spawn_submit(app, &cookie, &username, &secret);
                sub.conn_id = Some(conn_id);
                if let Some(conn) = app.conns.get_mut(&conn_id) {
                    conn.phase = ConnPhase::WaitingReply;
                    conn.last_error = None;
                }
                app.pending_submits.push(sub);
                wait_for_event(app, "pps-persistent-response-written", |a| {
                    a.conns
                        .get(&conn_id)
                        .is_some_and(|c| c.responses.len() > resp_len)
                })?;
                let written = app
                    .conns
                    .get(&conn_id)
                    .and_then(|c| c.responses.get(resp_len));
                if written != Some(&secret) {
                    return Err(fail(
                        "pps-secret-mismatch",
                        format!("expected {secret:?} on conn {conn_id}, got {written:?}"),
                    ));
                }
                if app
                    .conns
                    .values()
                    .any(|c| c.id > min_id && c.cookie == cookie)
                {
                    return Err(fail(
                        "pps-submit-opened-new-conn",
                        format!(
                            "submit on AwaitingPrompt conn {conn_id} for {cookie:?} unexpectedly opened a new connection"
                        ),
                    ));
                }
                return Ok(());
            }
            ConnPhase::Starting => {
                let min_id = max_conn_id(app);
                let mut sub = spawn_submit(app, &cookie, &username, &secret);
                sub.conn_id = Some(conn_id);
                sub.queued_while_starting = true;
                if let Some(conn) = app.conns.get_mut(&conn_id) {
                    conn.phase = ConnPhase::QueuedSecret;
                }
                app.pending_submits.push(sub);
                wait_for_snapshot(app, "pps-starting-submit-authenticating", |s| {
                    s.queue
                        .iter()
                        .find(|p| p.cookie == cookie)
                        .is_some_and(|p| p.status == PolkitPromptStatus::Authenticating)
                })?;
                settle_pause(app);
                if app
                    .conns
                    .values()
                    .any(|c| c.id > min_id && c.cookie == cookie)
                {
                    return Err(fail(
                        "pps-starting-submit-spawned-second-conn",
                        format!("submit while Starting for {cookie:?} opened a second connection"),
                    ));
                }
                return Ok(());
            }
            ConnPhase::QueuedSecret | ConnPhase::WaitingReply | ConnPhase::Finished => {}
        }
    }

    let min_id = max_conn_id(app);
    let old_conn = retire_active_conn(app, &cookie);
    let mut sub = spawn_submit(app, &cookie, &username, &secret);
    let new_conn = wait_new_conn_for(
        app,
        &cookie,
        &username,
        min_id,
        ConnPhase::QueuedSecret,
        pos == 0,
        pos != 0,
    )?;
    sub.conn_id = Some(new_conn);
    app.pending_submits.push(sub);
    if let Some(rec) = app.prompts.get_mut(&cookie) {
        rec.expected_selected = username;
    }
    if let Some(old_id) = old_conn {
        wait_conn_closed(app, old_id)?;
        drain_expected_submits(app, Some(old_id))?;
    }
    Ok(())
}

fn select_identity(
    app: &mut PpsApp,
    cookie: String,
    username: String,
) -> Result<(), (String, String)> {
    let snap = app.agent.snapshot();
    let pos = snap.queue.iter().position(|p| p.cookie == cookie);
    let exists_in_prompt = pos.is_some_and(|idx| {
        snap.queue[idx]
            .identities
            .iter()
            .any(|id| id.username == username)
    });
    let prev_user = pos.map(|idx| snap.queue[idx].selected_identity.clone());
    let is_front_polkit = pos == Some(0) && matches!(snap.queue[0].kind, PolkitPromptKind::Polkit);
    let min_id = max_conn_id(app);

    let updated = app.agent.select_identity(&cookie, &username);
    if updated != exists_in_prompt {
        return Err(fail(
            "pps-select-identity-membership",
            format!("select_identity({cookie:?}, {username:?})={updated} != {exists_in_prompt}"),
        ));
    }
    if !exists_in_prompt {
        return Ok(());
    }
    let changed = prev_user.as_deref() != Some(username.as_str());
    if !changed {
        settle_pause(app);
        if app
            .conns
            .values()
            .any(|c| c.id > min_id && c.cookie == cookie)
        {
            return Err(fail(
                "pps-select-same-identity-restarted",
                format!("selecting unchanged identity {username:?} restarted helper"),
            ));
        }
        return Ok(());
    }

    if let Some(rec) = app.prompts.get_mut(&cookie) {
        rec.expected_selected = username.clone();
    }
    let old_conn = retire_active_conn(app, &cookie);
    if let Some(old_id) = old_conn {
        wait_conn_closed(app, old_id)?;
        drain_expected_submits(app, Some(old_id))?;
    }
    if is_front_polkit {
        let _ = wait_new_conn_for(
            app,
            &cookie,
            &username,
            min_id,
            ConnPhase::Starting,
            true,
            false,
        )?;
        wait_for_snapshot(app, "pps-select-identity-cleared", |s| {
            s.queue.first().is_some_and(|p| {
                p.cookie == cookie
                    && p.selected_identity == username
                    && p.prompt_text.is_none()
                    && p.info_message.is_none()
                    && p.error_message.is_none()
                    && !p.echo_on
                    && p.session_active
            })
        })?;
    }
    Ok(())
}

fn restart_session(app: &mut PpsApp, cookie: String) -> Result<(), (String, String)> {
    let snap = app.agent.snapshot();
    let waiting_reply = app
        .active_conn_by_cookie
        .get(&cookie)
        .and_then(|id| app.conns.get(id))
        .is_some_and(|c| matches!(c.phase, ConnPhase::QueuedSecret | ConnPhase::WaitingReply));
    let expected = snap
        .queue
        .first()
        .is_some_and(|p| p.cookie == cookie && matches!(p.kind, PolkitPromptKind::Polkit))
        && !waiting_reply;
    let username = snap.queue.first().map(|p| p.selected_identity.clone());
    let min_id = max_conn_id(app);
    let old_conn = if expected {
        retire_active_conn(app, &cookie)
    } else {
        None
    };

    let started = app.agent.restart_session(&cookie);
    if started != expected {
        return Err(fail(
            "pps-restart-guard",
            format!("restart_session({cookie:?})={started} != {expected}"),
        ));
    }
    if !started {
        return Ok(());
    }
    if let Some(old_id) = old_conn {
        wait_conn_closed(app, old_id)?;
        drain_expected_submits(app, Some(old_id))?;
    }
    let user = username.expect("front username");
    let _ = wait_new_conn_for(
        app,
        &cookie,
        &user,
        min_id,
        ConnPhase::Starting,
        true,
        false,
    )?;
    wait_for_snapshot(app, "pps-restart-reset", |s| {
        s.queue.first().is_some_and(|p| {
            p.cookie == cookie
                && p.status == PolkitPromptStatus::Authenticating
                && p.prompt_text.is_none()
                && p.info_message.is_none()
                && p.error_message.is_none()
                && p.session_active
        })
    })?;
    Ok(())
}

fn cancel_one(app: &mut PpsApp, cookie: String) -> Result<(), (String, String)> {
    let snap = app.agent.snapshot();
    let existed = snap.queue.iter().any(|p| p.cookie == cookie);
    let was_front = snap.queue.first().is_some_and(|p| p.cookie == cookie);
    let min_id = max_conn_id(app);
    let old_conn = retire_active_conn(app, &cookie);
    if existed && let Some(rec) = app.prompts.get_mut(&cookie) {
        rec.expected_terminal = Some(PromptTerminal::Cancelled);
    }

    let cancelled = app.agent.cancel(&cookie);
    if cancelled != existed {
        return Err(fail(
            "pps-cancel-return",
            format!("cancel({cookie:?})={cancelled} != {existed}"),
        ));
    }
    if !cancelled {
        return Ok(());
    }
    if let Some(old_id) = old_conn {
        wait_conn_closed(app, old_id)?;
        drain_expected_submits(app, Some(old_id))?;
    }
    verify_prompt_reply(app, &cookie, PromptTerminal::Cancelled)?;
    if was_front {
        wait_promoted_front_if_needed(app, min_id)?;
    }
    Ok(())
}

fn cancel_all(app: &mut PpsApp) -> Result<(), (String, String)> {
    let cookies: Vec<String> = app
        .agent
        .snapshot()
        .queue
        .into_iter()
        .map(|p| p.cookie)
        .collect();
    let mut old_conns = Vec::new();
    for c in &cookies {
        if let Some(old_id) = retire_active_conn(app, c) {
            old_conns.push(old_id);
        }
        if let Some(rec) = app.prompts.get_mut(c) {
            rec.expected_terminal = Some(PromptTerminal::Cancelled);
        }
    }
    app.agent.cancel_all();
    if !app.agent.snapshot().queue.is_empty() {
        return Err(fail(
            "pps-cancel-all-not-empty",
            "queue non-empty after cancel_all",
        ));
    }
    for old_id in old_conns {
        wait_conn_closed(app, old_id)?;
        drain_expected_submits(app, Some(old_id))?;
    }
    for c in cookies {
        verify_prompt_reply(app, &c, PromptTerminal::Cancelled)?;
    }
    Ok(())
}

fn drain_expected_submits(
    app: &mut PpsApp,
    filter_conn: Option<u64>,
) -> Result<(), (String, String)> {
    let mut remaining = Vec::new();
    let pending = std::mem::take(&mut app.pending_submits);
    for mut sub in pending {
        let should_drain = match filter_conn {
            Some(cid) => {
                sub.conn_id == Some(cid) && !matches!(sub.expected, SubmitExpectation::Pending)
            }
            None => !matches!(sub.expected, SubmitExpectation::Pending),
        };
        if !should_drain {
            remaining.push(sub);
            continue;
        }
        let outcome = app
            .rt
            .block_on(async { tokio::time::timeout(WAIT_TIMEOUT, &mut sub.rx).await })
            .map_err(|_| {
                fail(
                    "pps-submit-timeout",
                    format!(
                        "submit {} (cookie={:?}, queued_while_starting={}) expected {:?} timed out",
                        sub.id, sub.cookie, sub.queued_while_starting, sub.expected
                    ),
                )
            })?
            .map_err(|_| {
                fail(
                    "pps-submit-channel-dropped",
                    format!("submit {} oneshot dropped", sub.id),
                )
            })?;
        verify_submit_outcome(&sub, &outcome)?;
    }
    app.pending_submits = remaining;
    Ok(())
}

fn verify_submit_outcome(
    sub: &PendingSubmit,
    actual: &Result<SubmitOutcome, ServiceError>,
) -> Result<(), (String, String)> {
    let ok = match (&sub.expected, actual) {
        (SubmitExpectation::Cancelled, Ok(SubmitOutcome::Cancelled)) => true,
        (SubmitExpectation::Succeeded, Ok(SubmitOutcome::Succeeded)) => true,
        (SubmitExpectation::Failed(exp), Ok(SubmitOutcome::Failed(got))) => exp == got,
        (
            SubmitExpectation::NeedsInput {
                prompt_text,
                echo_on,
                info_message,
                error_message,
            },
            Ok(SubmitOutcome::NeedsInput {
                prompt_text: got_text,
                echo_on: got_echo,
                info_message: got_info,
                error_message: got_err,
            }),
        ) => {
            prompt_text == got_text
                && echo_on == got_echo
                && info_message == got_info
                && error_message == got_err
        }
        _ => false,
    };
    if !ok {
        return Err(fail(
            "pps-submit-outcome-mismatch",
            format!(
                "submit {} (cookie={:?}, conn={:?}, queued_while_starting={}) expected {:?}, got {:?}",
                sub.id, sub.cookie, sub.conn_id, sub.queued_while_starting, sub.expected, actual
            ),
        ));
    }
    Ok(())
}

fn invalid_submit_probe(
    app: &mut PpsApp,
    cookie: String,
    username: String,
) -> Result<(), (String, String)> {
    let res = app.rt.block_on(
        app.agent
            .submit(&cookie, &username, "probe-secret".to_owned()),
    );
    if !matches!(res, Err(ServiceError::InvalidArgs(_))) {
        return Err(fail(
            "pps-invalid-submit-accepted",
            format!("submit({cookie:?}, {username:?}) expected InvalidArgs, got {res:?}"),
        ));
    }
    Ok(())
}

fn fallback_process_probe(app: &mut PpsApp, mode: FallbackMode) -> Result<(), (String, String)> {
    let dir = tempfile::tempdir().map_err(|e| fail("pps-fallback-tmp", format!("{e}")))?;
    let script_path = dir.path().join("mock-helper.sh");
    let body = match mode {
        FallbackMode::Exit0WithoutSuccess => {
            "#!/bin/sh\nIFS= read -r _c\necho 'PAM_PROMPT_ECHO_OFF Password:'\nIFS= read -r _p\nexit 0\n"
        }
        FallbackMode::SuccessWithExit1 => {
            "#!/bin/sh\nIFS= read -r _c\necho 'PAM_PROMPT_ECHO_OFF Password:'\nIFS= read -r _p\necho SUCCESS\nexit 1\n"
        }
        FallbackMode::MultiStepSuccess => {
            "#!/bin/sh\nIFS= read -r _c\necho 'PAM_TEXT_INFO Step 1'\necho 'PAM_PROMPT_ECHO_OFF Password:'\nIFS= read -r pw\nif [ \"$pw\" != 'pw-1' ]; then echo FAILURE; exit 1; fi\necho 'PAM_PROMPT_ECHO_ON OTP:'\nIFS= read -r otp\nif [ \"$otp\" = '123456' ]; then echo SUCCESS; exit 0; fi\necho FAILURE\nexit 1\n"
        }
    };
    fs::write(&script_path, body).map_err(|e| fail("pps-fallback-write", format!("{e}")))?;
    fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755))
        .map_err(|e| fail("pps-fallback-chmod", format!("{e}")))?;

    let agent = PolkitAgent::offline_with_helpers(PolkitHelperConfig {
        polkit_helper_program: script_path,
        polkit_helper_socket: Some(dir.path().join("missing.socket")),
        udisksctl_program: PathBuf::from(DEFAULT_UDISKSCTL_PROGRAM),
    });
    let mut reply_rx = agent.enqueue_test_prompt(
        "fb-cookie",
        "org.freedesktop.policykit.exec",
        "Fallback",
        "",
        vec![PolkitIdentity {
            kind: "unix-user".to_owned(),
            uid: Some(1000),
            username: "alice".to_owned(),
        }],
    );

    match mode {
        FallbackMode::Exit0WithoutSuccess | FallbackMode::SuccessWithExit1 => {
            let out = app
                .rt
                .block_on(agent.submit("fb-cookie", "alice", "pw".to_owned()))
                .map_err(|e| fail("pps-fallback-err", format!("{e}")))?;
            if !matches!(out, SubmitOutcome::Failed(_)) {
                return Err(fail(
                    "pps-fallback-strict-success",
                    format!("{mode:?} expected Failed, got {out:?}"),
                ));
            }
            if reply_rx.try_recv().is_ok() {
                return Err(fail(
                    "pps-fallback-reply-resolved",
                    format!("{mode:?} resolved BeginAuthentication reply on failure"),
                ));
            }
        }
        FallbackMode::MultiStepSuccess => {
            let step2 = app
                .rt
                .block_on(agent.submit("fb-cookie", "alice", "pw-1".to_owned()))
                .map_err(|e| fail("pps-fallback-step1", format!("{e}")))?;
            if step2
                != (SubmitOutcome::NeedsInput {
                    prompt_text: "OTP:".to_owned(),
                    echo_on: true,
                    info_message: Some("Step 1".to_owned()),
                    error_message: None,
                })
            {
                return Err(fail(
                    "pps-fallback-multistep-needs-input",
                    format!("expected NeedsInput OTP, got {step2:?}"),
                ));
            }
            let done = app
                .rt
                .block_on(agent.submit("fb-cookie", "alice", "123456".to_owned()))
                .map_err(|e| fail("pps-fallback-step2", format!("{e}")))?;
            if done != SubmitOutcome::Succeeded {
                return Err(fail(
                    "pps-fallback-multistep-success",
                    format!("expected Succeeded, got {done:?}"),
                ));
            }
            if !matches!(reply_rx.try_recv(), Ok(Ok(()))) {
                return Err(fail(
                    "pps-fallback-multistep-reply",
                    "expected Ok(()) reply after MultiStepSuccess",
                ));
            }
        }
    }
    Ok(())
}

fn helper_line_probe(line: &str) -> Result<(), (String, String)> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    let parsed = parse_helper_line(line);
    let matches_kw = |kw: &str| {
        trimmed == kw
            || trimmed
                .strip_prefix(kw)
                .is_some_and(|rest| rest.starts_with(char::is_whitespace))
    };
    let ok = match &parsed {
        HelperLine::Success => trimmed == "SUCCESS",
        HelperLine::Failure => trimmed == "FAILURE",
        HelperLine::PamPromptEchoOff(_) => matches_kw("PAM_PROMPT_ECHO_OFF"),
        HelperLine::PamPromptEchoOn(_) => matches_kw("PAM_PROMPT_ECHO_ON"),
        HelperLine::PamErrorMsg(_) => matches_kw("PAM_ERROR_MSG"),
        HelperLine::PamTextInfo(_) => matches_kw("PAM_TEXT_INFO"),
        HelperLine::Unknown(u) => u == trimmed,
    };
    if !ok {
        return Err(fail(
            "pps-helper-line-delimiter",
            format!("parse_helper_line({line:?}) = {parsed:?} violated keyword delimiter rule"),
        ));
    }
    Ok(())
}

fn starting_race_probe(app: &mut PpsApp, terminal: HelperMsg) -> Result<(), (String, String)> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    let dir = tempfile::tempdir().map_err(|e| fail("pps-race-tmp", format!("{e}")))?;
    let sock_path = dir.path().join("race.socket");
    let wire = format_msg(&terminal);
    app.rt.block_on(async {
        let mut listener =
            UnixListener::bind(&sock_path).map_err(|e| fail("pps-race-bind", format!("{e}")))?;
        let agent = Arc::new(PolkitAgent::offline_with_helpers(PolkitHelperConfig {
            polkit_helper_program: dir.path().join("missing-helper"),
            polkit_helper_socket: Some(sock_path),
            udisksctl_program: PathBuf::from(DEFAULT_UDISKSCTL_PROGRAM),
        }));
        agent.attach_runtime(&tokio::runtime::Handle::current());
        let ids = vec![PolkitIdentity {
            kind: "unix-user".to_owned(),
            uid: Some(1000),
            username: "alice".to_owned(),
        }];

        for iter in 0..10 {
            let cookie = format!("race-{iter}");
            let reply_rx = agent.enqueue_test_prompt(
                cookie.clone(),
                "org.freedesktop.policykit.exec",
                "Race",
                "",
                ids.clone(),
            );
            let (stream, _) = tokio::time::timeout(WAIT_TIMEOUT, listener.accept())
                .await
                .map_err(|_| fail("pps-race-accept", "timed out waiting for helper connect"))?
                .map_err(|e| fail("pps-race-accept", format!("{e}")))?;
            let (read_half, mut write_half) = stream.into_split();
            let mut lines = BufReader::new(read_half).lines();
            let _ = tokio::time::timeout(WAIT_TIMEOUT, lines.next_line()).await;
            let _ = tokio::time::timeout(WAIT_TIMEOUT, lines.next_line()).await;

            // Keep accepting retry connections if submit() arrives after Failure/EOF closed session 1.
            let (retry_stop_tx, mut retry_stop_rx) = oneshot::channel::<()>();
            let retry_wire = wire.clone();
            let retry_listener = listener;
            let retry_task = tokio::spawn(async move {
                let mut accepted = 0usize;
                loop {
                    tokio::select! {
                        _ = &mut retry_stop_rx => break,
                        res = retry_listener.accept() => {
                            let Ok((s, _)) = res else { break };
                            accepted += 1;
                            let (r, mut w) = s.into_split();
                            let mut ls = BufReader::new(r).lines();
                            let _ = ls.next_line().await;
                            let _ = ls.next_line().await;
                            if let Some(bytes) = &retry_wire {
                                let _ = w.write_all(bytes).await;
                                let _ = w.flush().await;
                            }
                            drop(w);
                        }
                    }
                }
                (retry_listener, accepted)
            });

            let agent_sub = Arc::clone(&agent);
            let cookie_sub = cookie.clone();
            let submit_task = tokio::spawn(async move {
                agent_sub
                    .submit(&cookie_sub, "alice", "pw".to_owned())
                    .await
            });
            tokio::time::sleep(Duration::from_millis(2)).await;
            if let Some(bytes) = &wire {
                let _ = write_half.write_all(bytes).await;
                let _ = write_half.flush().await;
            }
            drop(write_half);
            drop(lines);

            let submit_res = tokio::time::timeout(WAIT_TIMEOUT, submit_task)
                .await
                .map_err(|_| fail("pps-race-timeout", format!("iter {iter} submit timed out")))?
                .map_err(|e| fail("pps-race-join", format!("{e}")))?;
            let _ = retry_stop_tx.send(());
            let (returned_listener, _retries) = retry_task
                .await
                .map_err(|e| fail("pps-race-retry-join", format!("{e}")))?;
            listener = returned_listener;
            let expected_ok = match (&terminal, &submit_res) {
                (HelperMsg::Success, Ok(SubmitOutcome::Succeeded)) => true,
                // Success may remove the prompt before the spawned submit() task enters submission_target().
                (HelperMsg::Success, Err(ServiceError::InvalidArgs(msg)))
                    if msg.contains("unknown polkit prompt cookie") =>
                {
                    true
                }
                (HelperMsg::Failure | HelperMsg::CloseEof, Ok(SubmitOutcome::Failed(_))) => true,
                (HelperMsg::Success | HelperMsg::Failure | HelperMsg::CloseEof, _) => false,
                _ => true,
            };
            if !expected_ok {
                return Err(fail(
                    "pps-starting-race-lost-outcome",
                    format!(
                        "submit racing {terminal:?} at iter {iter} returned {submit_res:?} instead of matching terminal outcome"
                    ),
                ));
            }
            match terminal {
                HelperMsg::Success => {
                    if !matches!(
                        tokio::time::timeout(WAIT_TIMEOUT, reply_rx).await,
                        Ok(Ok(Ok(())))
                    ) {
                        return Err(fail("pps-race-reply", "expected Ok(()) reply on Success"));
                    }
                }
                _ => {
                    let _ = agent.cancel(&cookie);
                }
            }
        }
        Ok(())
    })
}
