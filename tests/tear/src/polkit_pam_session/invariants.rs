// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;

use kylver_services::polkit::{PolkitDbusError, PolkitPromptKind, PolkitPromptStatus};
use tear_host::Failure;

use super::PpsApp;
use super::PromptTerminal;

pub(super) fn check_all(app: &PpsApp) -> Result<(), Failure> {
    let snap = app.agent.snapshot();
    if snap.active != snap.queue.first().cloned() {
        return Err(Failure::assert(
            "pps-active-equals-front",
            "PolkitSnapshot.active != queue.first()",
        ));
    }
    check_unique_cookies(&snap.queue)?;
    check_priority_order(&snap.queue)?;
    check_prompt_and_conn_invariants(app, &snap.queue)
}

fn check_unique_cookies(queue: &[kylver_services::polkit::PolkitPrompt]) -> Result<(), Failure> {
    let mut seen = BTreeSet::new();
    for prompt in queue {
        if !seen.insert(prompt.cookie.as_str()) {
            return Err(Failure::assert(
                "pps-unique-cookies",
                format!("duplicate cookie {:?} in queue", prompt.cookie),
            ));
        }
    }
    Ok(())
}

fn check_priority_order(queue: &[kylver_services::polkit::PolkitPrompt]) -> Result<(), Failure> {
    let first_drive = queue
        .iter()
        .position(|p| matches!(p.kind, PolkitPromptKind::DriveUnlock { .. }));
    let last_polkit = queue
        .iter()
        .rposition(|p| matches!(p.kind, PolkitPromptKind::Polkit));
    if let (Some(drive_idx), Some(polkit_idx)) = (first_drive, last_polkit)
        && polkit_idx > drive_idx
    {
        return Err(Failure::assert(
            "pps-priority-order",
            "Polkit prompt appeared after DriveUnlock prompt",
        ));
    }
    Ok(())
}

fn check_prompt_and_conn_invariants(
    app: &PpsApp,
    queue: &[kylver_services::polkit::PolkitPrompt],
) -> Result<(), Failure> {
    let live_cookies: BTreeSet<&str> = queue.iter().map(|p| p.cookie.as_str()).collect();
    for (cookie, rec) in &app.prompts {
        if !rec.kind_is_polkit {
            continue;
        }
        let in_queue = live_cookies.contains(cookie.as_str());
        if in_queue && rec.expected_terminal.is_some() {
            return Err(Failure::assert(
                "pps-terminated-still-queued",
                format!(
                    "prompt {cookie:?} marked {:?} still in queue",
                    rec.expected_terminal
                ),
            ));
        }
        if !in_queue && rec.expected_terminal.is_none() {
            return Err(Failure::assert(
                "pps-unexpected-removal",
                format!("prompt {cookie:?} vanished from queue unexpectedly"),
            ));
        }
        if in_queue
            && let Some(rx) = &rec.reply_rx
            && !rx.is_empty()
        {
            return Err(Failure::assert(
                "pps-live-prompt-reply-ready",
                format!("live prompt {cookie:?} already resolved BeginAuthentication reply"),
            ));
        }
    }

    for conn in app.conns.values() {
        let Some(rec) = app.prompts.get(&conn.cookie) else {
            return Err(Failure::assert(
                "pps-conn-unknown-cookie",
                format!(
                    "connection {} opened for unknown cookie {:?}",
                    conn.id, conn.cookie
                ),
            ));
        };
        if !rec.identities.iter().any(|u| u == &conn.username) {
            return Err(Failure::assert(
                "pps-conn-unauthorized-user",
                format!(
                    "connection {} opened for unauthorized user {:?} on {:?}",
                    conn.id, conn.username, conn.cookie
                ),
            ));
        }
        if !conn.opened_for_front && !conn.explicit_submit {
            return Err(Failure::assert(
                "pps-queue-gating-violated",
                format!(
                    "connection {} auto-started for non-front queued prompt {:?}",
                    conn.id, conn.cookie
                ),
            ));
        }
    }

    if let Some(front) = queue.first()
        && matches!(front.kind, PolkitPromptKind::Polkit)
        && matches!(front.status, PolkitPromptStatus::Error(_))
        && front.session_active
    {
        return Err(Failure::assert(
            "pps-error-still-active",
            format!(
                "failed prompt {:?} reported session_active=true",
                front.cookie
            ),
        ));
    }

    Ok(())
}

pub(super) fn check_reply_matches(
    cookie: &str,
    term: PromptTerminal,
    reply: Result<Result<(), PolkitDbusError>, oneshot_err::RecvError>,
) -> Result<(), (String, String)> {
    match (term, reply) {
        (PromptTerminal::Succeeded, Ok(Ok(()))) => Ok(()),
        (PromptTerminal::Cancelled, Ok(Err(PolkitDbusError::Cancelled(_)))) => Ok(()),
        other => Err((
            "pps-reply-outcome-mismatch".to_owned(),
            format!("cookie {cookie:?} expected {term:?}, got {other:?}"),
        )),
    }
}

use tokio::sync::oneshot::error as oneshot_err;
