// SPDX-License-Identifier: MIT

use std::sync::Arc;
use std::sync::atomic::Ordering;

use tokio::sync::{mpsc, oneshot};

use super::helpers::{
    HelperRequest, SessionResponse, SessionUpdate, run_polkit_helper_session, run_udisks_unlock,
};
use super::{
    PolkitAgent, PolkitAgentInner, PolkitPromptKind, PolkitPromptStatus, SecretBytes, ServiceError,
    SubmitOutcome, validate_polkit_cookie, validate_polkit_username,
};

const SESSION_RESPONSE_CAPACITY: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionPhase {
    Starting,
    AwaitingPrompt,
    WaitingReply,
}

pub(super) struct ActiveSession {
    pub(super) attempt_id: u64,
    pub(super) username: String,
    phase: SessionPhase,
    pub(super) cancel_tx: Option<oneshot::Sender<()>>,
    pub(super) response_tx: Option<mpsc::Sender<SessionResponse>>,
}

impl PolkitAgentInner {
    fn next_attempt_id(&self) -> u64 {
        self.next_attempt_id
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1)
    }

    fn insert_active_session(&self, cookie: &str, session: ActiveSession) {
        let prev = {
            let mut map = self
                .active_sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.insert(cookie.to_owned(), session)
        };
        if let Some(mut old) = prev
            && let Some(tx) = old.cancel_tx.take()
        {
            let _ = tx.send(());
        }
    }

    // Only remove our own attempt's session so an earlier cancelled attempt cannot
    // strip a newer in-flight session's handle or overwrite its state.
    pub(super) fn remove_session(&self, cookie: &str, attempt_id: u64) -> bool {
        let mut map = self
            .active_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if map.get(cookie).is_some_and(|s| s.attempt_id == attempt_id) {
            map.remove(cookie);
            true
        } else {
            false
        }
    }

    pub(super) fn abort_session(&self, cookie: &str) {
        let removed = self
            .active_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(cookie);
        if let Some(mut old) = removed
            && let Some(tx) = old.cancel_tx.take()
        {
            let _ = tx.send(());
        }
    }

    pub(super) fn mark_session_started(&self, cookie: &str, attempt_id: u64) -> bool {
        let updated = {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = st.prompts.iter_mut().find(|e| e.prompt.cookie == cookie) {
                entry.attempt_id = attempt_id;
                entry.prompt.status = PolkitPromptStatus::Authenticating;
                entry.prompt.prompt_text = None;
                entry.prompt.echo_on = false;
                entry.prompt.info_message = None;
                entry.prompt.error_message = None;
                entry.prompt.session_active = true;
                true
            } else {
                false
            }
        };
        if updated {
            self.notify();
        }
        updated
    }

    pub(super) fn apply_session_update(
        &self,
        cookie: &str,
        attempt_id: u64,
        update: SessionUpdate,
    ) {
        let update_phase = match &update {
            SessionUpdate::Prompt { .. } => Some(SessionPhase::AwaitingPrompt),
            SessionUpdate::Submitting => Some(SessionPhase::WaitingReply),
            SessionUpdate::Info(_) | SessionUpdate::Error(_) => None,
        };
        let updated = {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = st
                .prompts
                .iter_mut()
                .find(|e| e.prompt.cookie == cookie && e.attempt_id == attempt_id)
            {
                match update {
                    SessionUpdate::Prompt {
                        prompt_text,
                        echo_on,
                    } => {
                        entry.prompt.prompt_text = Some(prompt_text);
                        entry.prompt.echo_on = echo_on;
                        entry.prompt.status = PolkitPromptStatus::AwaitingInput;
                        entry.prompt.session_active = true;
                    }
                    SessionUpdate::Info(msg) => {
                        entry.prompt.info_message = Some(msg);
                    }
                    SessionUpdate::Error(msg) => {
                        entry.prompt.error_message = Some(msg);
                    }
                    SessionUpdate::Submitting => {
                        entry.prompt.status = PolkitPromptStatus::Authenticating;
                        entry.prompt.error_message = None;
                    }
                }
                // Lock order is strictly state -> active_sessions so snapshot() never shows
                // AwaitingInput before take_session_response_tx() sees AwaitingPrompt.
                self.set_session_phase_for_update(cookie, attempt_id, update_phase);
                true
            } else {
                false
            }
        };
        if updated {
            self.notify();
        }
    }

    fn set_session_phase_for_update(
        &self,
        cookie: &str,
        attempt_id: u64,
        phase: Option<SessionPhase>,
    ) {
        let Some(phase) = phase else {
            return;
        };
        let mut map = self
            .active_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(session) = map.get_mut(cookie)
            && session.attempt_id == attempt_id
        {
            session.phase = phase;
        }
    }

    pub(super) fn finish_session(
        self: &Arc<Self>,
        cookie: &str,
        attempt_id: u64,
        outcome: &Result<SubmitOutcome, ServiceError>,
    ) -> Result<SubmitOutcome, ServiceError> {
        let still_current = self.remove_session(cookie, attempt_id);
        match outcome {
            Ok(SubmitOutcome::Succeeded) => {
                if self.complete_prompt_success(cookie, attempt_id) {
                    Ok(SubmitOutcome::Succeeded)
                } else {
                    Ok(SubmitOutcome::Cancelled)
                }
            }
            Ok(SubmitOutcome::Failed(msg)) => {
                if still_current {
                    self.mark_session_failed(cookie, attempt_id, msg.clone());
                }
                Ok(SubmitOutcome::Failed(msg.clone()))
            }
            Ok(SubmitOutcome::Cancelled) => Ok(SubmitOutcome::Cancelled),
            Ok(out @ SubmitOutcome::NeedsInput { .. }) => Ok(out.clone()),
            Err(err) => {
                if still_current {
                    self.mark_session_failed(cookie, attempt_id, err.to_string());
                }
                Err(ServiceError::Dbus(err.to_string()))
            }
        }
    }

    fn mark_session_failed(&self, cookie: &str, attempt_id: u64, message: String) {
        let updated = {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = st
                .prompts
                .iter_mut()
                .find(|e| e.prompt.cookie == cookie && e.attempt_id == attempt_id)
            {
                entry.prompt.status = PolkitPromptStatus::Error(message);
                entry.prompt.session_active = false;
                entry.prompt.prompt_text = None;
                entry.prompt.echo_on = false;
                entry.prompt.error_message = None;
                true
            } else {
                false
            }
        };
        if updated {
            self.notify();
        }
    }

    pub(super) fn runtime_handle(&self) -> Option<tokio::runtime::Handle> {
        self.rt_handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .or_else(|| tokio::runtime::Handle::try_current().ok())
    }

    pub(super) fn start_front_session_if_ready(self: &Arc<Self>) {
        let Some(rt) = self
            .rt_handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        else {
            return;
        };
        let target = {
            let st = self
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.prompts.front().and_then(|entry| {
                matches!(entry.prompt.kind, PolkitPromptKind::Polkit).then(|| {
                    (
                        entry.prompt.cookie.clone(),
                        entry.prompt.selected_identity.clone(),
                    )
                })
            })
        };
        let Some((cookie, username)) = target else {
            return;
        };
        let already_running = {
            let map = self
                .active_sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.get(&cookie).is_some_and(|s| s.username == username)
        };
        if !already_running {
            let _ = self.spawn_polkit_session(&cookie, &username, &rt, None);
        }
    }

    pub(super) fn spawn_polkit_session(
        self: &Arc<Self>,
        cookie: &str,
        username: &str,
        rt: &tokio::runtime::Handle,
        initial_response: Option<SessionResponse>,
    ) -> bool {
        let attempt_id = self.next_attempt_id();
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let (response_tx, response_rx) = mpsc::channel(SESSION_RESPONSE_CAPACITY);

        let initial_phase = if initial_response.is_some() {
            SessionPhase::WaitingReply
        } else {
            SessionPhase::Starting
        };
        self.insert_active_session(
            cookie,
            ActiveSession {
                attempt_id,
                username: username.to_owned(),
                phase: initial_phase,
                cancel_tx: Some(cancel_tx),
                response_tx: Some(response_tx),
            },
        );

        // Verify prompt is still queued AFTER inserting our session handle so a concurrent
        // cancel_prompt/cancel_all either removes our handle or causes mark_session_started
        // to return false before we ever connect or spawn a helper.
        if !self.mark_session_started(cookie, attempt_id) {
            self.remove_session(cookie, attempt_id);
            if let Some(mut resp) = initial_response {
                resp.secret.zeroize_now();
                let _ = resp.reply_tx.send(Ok(SubmitOutcome::Cancelled));
            }
            return false;
        }

        let inner = Arc::clone(self);
        let helpers = self.helpers.clone();
        let cookie_owned = cookie.to_owned();
        let username_owned = username.to_owned();
        rt.spawn(async move {
            let update_inner = Arc::clone(&inner);
            let update_cookie = cookie_owned.clone();
            let result = run_polkit_helper_session(
                &helpers,
                HelperRequest {
                    cookie: cookie_owned.clone(),
                    username: username_owned,
                },
                initial_response,
                response_rx,
                cancel_rx,
                move |update| update_inner.apply_session_update(&update_cookie, attempt_id, update),
            )
            .await;
            let final_outcome = inner.finish_session(&cookie_owned, attempt_id, &result.outcome);
            let settled = match &result.outcome {
                Err(_) if final_outcome.is_err() => result.outcome,
                _ => final_outcome,
            };
            super::helpers::SessionResult {
                outcome: Ok(SubmitOutcome::Cancelled),
                waiters: result.waiters,
            }
            .resolve_waiters(settled);
        });
        true
    }

    fn take_session_response_tx(
        &self,
        cookie: &str,
        username: &str,
    ) -> Option<mpsc::Sender<SessionResponse>> {
        let mut map = self
            .active_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let session = map.get_mut(cookie)?;
        if session.username != username
            || !matches!(
                session.phase,
                SessionPhase::Starting | SessionPhase::AwaitingPrompt
            )
        {
            return None;
        }
        session.phase = SessionPhase::WaitingReply;
        session.response_tx.clone()
    }

    fn sync_selected_identity_for_submit(&self, cookie: &str, username: &str) -> bool {
        let changed = {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = st.prompts.iter_mut().find(|e| e.prompt.cookie == cookie)
                && entry.prompt.selected_identity != username
            {
                entry.prompt.selected_identity = username.to_owned();
                true
            } else {
                false
            }
        };
        if changed {
            self.abort_session(cookie);
        }
        changed
    }
}

impl PolkitAgent {
    fn submission_target(
        &self,
        cookie: &str,
        username: &str,
        secret: &mut SecretBytes,
    ) -> Result<(PolkitPromptKind, String), ServiceError> {
        if let Err(err) = validate_polkit_cookie(cookie) {
            secret.zeroize_now();
            return Err(err);
        }

        let prompt_info = {
            let st = self
                .inner
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.prompts
                .iter()
                .find(|e| e.prompt.cookie == cookie)
                .map(|e| {
                    (
                        e.prompt.kind.clone(),
                        e.prompt.selected_identity.clone(),
                        e.prompt.identities.clone(),
                    )
                })
        }
        .ok_or_else(|| {
            secret.zeroize_now();
            ServiceError::InvalidArgs(format!("unknown polkit prompt cookie: {cookie}"))
        })?;

        let (kind, fallback_user, identities) = prompt_info;
        let effective_user = if username.is_empty() {
            fallback_user
        } else {
            username.to_owned()
        };

        if matches!(kind, PolkitPromptKind::Polkit)
            && let Err(err) = validate_polkit_username(&effective_user, &identities)
        {
            secret.zeroize_now();
            return Err(err);
        }
        Ok((kind, effective_user))
    }

    async fn submit_drive_unlock(
        &self,
        cookie: &str,
        device: &str,
        mut secret: SecretBytes,
    ) -> Result<SubmitOutcome, ServiceError> {
        let attempt_id = self.inner.next_attempt_id();
        let (cancel_tx, cancel_rx) = oneshot::channel();
        self.inner.insert_active_session(
            cookie,
            ActiveSession {
                attempt_id,
                username: String::new(),
                phase: SessionPhase::WaitingReply,
                cancel_tx: Some(cancel_tx),
                response_tx: None,
            },
        );
        if !self.inner.mark_session_started(cookie, attempt_id) {
            self.inner.remove_session(cookie, attempt_id);
            secret.zeroize_now();
            return Ok(SubmitOutcome::Cancelled);
        }
        let outcome = run_udisks_unlock(
            &self.inner.helpers.udisksctl_program,
            device,
            secret,
            cancel_rx,
        )
        .await;
        let res = self.inner.finish_session(cookie, attempt_id, &outcome);
        match outcome {
            Err(err) if res.is_err() => Err(err),
            _ => res,
        }
    }

    pub async fn submit(
        &self,
        cookie: &str,
        username: &str,
        password: String,
    ) -> Result<SubmitOutcome, ServiceError> {
        let mut secret = SecretBytes::from_string(password);
        let (kind, effective_user) = self.submission_target(cookie, username, &mut secret)?;

        if let PolkitPromptKind::DriveUnlock { device, .. } = kind {
            return self.submit_drive_unlock(cookie, &device, secret).await;
        }

        let switched = self
            .inner
            .sync_selected_identity_for_submit(cookie, &effective_user);
        let (reply_tx, reply_rx) = oneshot::channel();
        let mut response = SessionResponse { secret, reply_tx };

        if !switched
            && let Some(response_tx) = self.inner.take_session_response_tx(cookie, &effective_user)
        {
            match response_tx.send(response).await {
                Ok(()) => {
                    return reply_rx.await.unwrap_or(Ok(SubmitOutcome::Cancelled));
                }
                Err(send_err) => {
                    // The previous session exited right before send; spawn a fresh session with the secret.
                    response = send_err.0;
                }
            }
        }

        let rt = tokio::runtime::Handle::current();
        let _ = self
            .inner
            .spawn_polkit_session(cookie, &effective_user, &rt, Some(response));
        reply_rx.await.unwrap_or(Ok(SubmitOutcome::Cancelled))
    }

    pub fn restart_session(&self, cookie: &str) -> bool {
        let Some(rt) = self.inner.runtime_handle() else {
            return false;
        };
        let target = {
            let st = self
                .inner
                .state
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.prompts.front().and_then(|entry| {
                (entry.prompt.cookie == cookie
                    && matches!(entry.prompt.kind, PolkitPromptKind::Polkit))
                .then(|| entry.prompt.selected_identity.clone())
            })
        };
        let Some(username) = target else {
            return false;
        };
        self.inner
            .spawn_polkit_session(cookie, &username, &rt, None)
    }
}
