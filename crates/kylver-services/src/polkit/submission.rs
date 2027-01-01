// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use tokio::sync::{mpsc, oneshot};

use super::helpers::{
    HelperRequest, SessionResponse, SessionUpdate, run_polkit_helper_session, run_udisks_unlock,
};
use super::{
    PolkitAgent, PolkitAgentInner, PolkitPromptKind, PolkitPromptStatus, PromptEntry, SecretBytes,
    ServiceError, SubmitOutcome, validate_polkit_cookie, validate_polkit_username,
};

const SESSION_RESPONSE_CAPACITY: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SessionPhase {
    Starting,
    AwaitingPrompt,
    WaitingReply,
}

pub(super) struct ActiveSession {
    pub(super) attempt_id: u64,
    pub(super) username: String,
    pub(super) phase: SessionPhase,
    pub(super) cancel_tx: Option<oneshot::Sender<()>>,
    pub(super) response_tx: Option<mpsc::Sender<SessionResponse>>,
}

pub(super) fn cancel_session(old: Option<ActiveSession>) {
    if let Some(mut session) = old
        && let Some(tx) = session.cancel_tx.take()
    {
        let _ = tx.send(());
    }
}

fn validated_polkit_session_target(entry: &PromptEntry) -> Option<(String, String)> {
    if !matches!(entry.prompt.kind, PolkitPromptKind::Polkit) || entry.prompt.identities.is_empty()
    {
        return None;
    }
    validate_polkit_cookie(&entry.prompt.cookie).ok()?;
    validate_polkit_username(&entry.prompt.selected_identity, &entry.prompt.identities).ok()?;
    Some((
        entry.prompt.cookie.clone(),
        entry.prompt.selected_identity.clone(),
    ))
}

fn apply_session_started(entry: &mut PromptEntry, attempt_id: u64) {
    entry.attempt_id = attempt_id;
    entry.had_prompt = false;
    entry.prompt.status = PolkitPromptStatus::Authenticating;
    entry.prompt.prompt_text = None;
    entry.prompt.echo_on = false;
    entry.prompt.info_message = None;
    entry.prompt.error_message = None;
    entry.prompt.session_active = true;
}

struct SubmitCancelGuard {
    inner: Arc<PolkitAgentInner>,
    cookie: String,
    attempt_id: u64,
    disarmed: bool,
}

impl SubmitCancelGuard {
    fn new(inner: &Arc<PolkitAgentInner>, cookie: &str, attempt_id: u64) -> Self {
        Self {
            inner: Arc::clone(inner),
            cookie: cookie.to_owned(),
            attempt_id,
            disarmed: false,
        }
    }

    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for SubmitCancelGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            self.inner.abort_attempt(&self.cookie, self.attempt_id);
        }
    }
}

struct PreparedPolkitSession {
    cookie: String,
    username: String,
    attempt_id: u64,
    displaced: Option<ActiveSession>,
    response_rx: mpsc::Receiver<SessionResponse>,
    cancel_rx: oneshot::Receiver<()>,
}

enum SubmitDispatch {
    Cancelled,
    SendExisting {
        username: String,
        attempt_id: u64,
        response_tx: mpsc::Sender<SessionResponse>,
    },
    Spawn {
        prepared: PreparedPolkitSession,
    },
}

impl PolkitAgentInner {
    fn next_attempt_id(&self) -> u64 {
        self.next_attempt_id
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1)
    }

    pub(super) fn take_active_session_locked(&self, cookie: &str) -> Option<ActiveSession> {
        self.active_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(cookie)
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
        cancel_session(self.take_active_session_locked(cookie));
    }

    pub(super) fn abort_attempt(&self, cookie: &str, attempt_id: u64) {
        let (removed, updated) = {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut map = self
                .active_sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let removed = if map.get(cookie).is_some_and(|s| s.attempt_id == attempt_id) {
                map.remove(cookie)
            } else {
                None
            };
            let updated = if removed.is_some()
                && let Some(entry) = st
                    .prompts
                    .iter_mut()
                    .find(|e| e.prompt.cookie == cookie && e.attempt_id == attempt_id)
            {
                entry.attempt_id = 0;
                entry.had_prompt = false;
                entry.prompt.session_active = false;
                if matches!(entry.prompt.status, PolkitPromptStatus::Authenticating) {
                    entry.prompt.status = PolkitPromptStatus::AwaitingInput;
                }
                if matches!(entry.prompt.kind, PolkitPromptKind::Polkit) {
                    entry.prompt.prompt_text = None;
                    entry.prompt.echo_on = false;
                }
                true
            } else {
                false
            };
            (removed, updated)
        };
        cancel_session(removed);
        if updated {
            self.notify();
        }
    }

    fn prepare_session_in_map(
        &self,
        active_sessions: &mut HashMap<String, ActiveSession>,
        entry: &mut PromptEntry,
        cookie: String,
        username: String,
        phase: SessionPhase,
    ) -> PreparedPolkitSession {
        let attempt_id = self.next_attempt_id();
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let (response_tx, response_rx) = mpsc::channel(SESSION_RESPONSE_CAPACITY);
        let displaced = active_sessions.insert(
            cookie.clone(),
            ActiveSession {
                attempt_id,
                username: username.clone(),
                phase,
                cancel_tx: Some(cancel_tx),
                response_tx: Some(response_tx),
            },
        );
        apply_session_started(entry, attempt_id);
        PreparedPolkitSession {
            cookie,
            username,
            attempt_id,
            displaced,
            response_rx,
            cancel_rx,
        }
    }

    fn spawn_helper_task(
        self: &Arc<Self>,
        prepared: PreparedPolkitSession,
        initial_response: Option<SessionResponse>,
        rt: &tokio::runtime::Handle,
    ) {
        let PreparedPolkitSession {
            cookie,
            username,
            attempt_id,
            displaced,
            response_rx,
            cancel_rx,
        } = prepared;
        cancel_session(displaced);
        self.notify();

        let inner = Arc::clone(self);
        let helpers = self.helpers.clone();
        rt.spawn(async move {
            let update_inner = Arc::clone(&inner);
            let update_cookie = cookie.clone();
            let result = run_polkit_helper_session(
                &helpers,
                HelperRequest {
                    cookie: cookie.clone(),
                    username,
                },
                initial_response,
                response_rx,
                cancel_rx,
                move |update| update_inner.apply_session_update(&update_cookie, attempt_id, update),
            )
            .await;
            let final_outcome = inner.finish_session(&cookie, attempt_id, &result.outcome);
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
                        entry.had_prompt = true;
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
                        entry.had_prompt = true;
                        entry.prompt.status = PolkitPromptStatus::Authenticating;
                        entry.prompt.error_message = None;
                    }
                }
                // Lock order is strictly state -> active_sessions so snapshot() never shows
                // AwaitingInput before take_session_response_tx_locked() sees AwaitingPrompt.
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
                if still_current && self.complete_prompt_success(cookie, attempt_id) {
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
                if entry.had_prompt {
                    entry.prompt.info_message = None;
                }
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
        let prepared = {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(entry) = st.prompts.front_mut() else {
                return;
            };
            let Some((cookie, username)) = validated_polkit_session_target(entry) else {
                return;
            };
            let mut map = self
                .active_sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let already_running = map.get(&cookie).is_some_and(|s| s.username == username);
            if already_running {
                return;
            }
            self.prepare_session_in_map(&mut map, entry, cookie, username, SessionPhase::Starting)
        };
        self.spawn_helper_task(prepared, None, &rt);
    }

    pub(super) fn spawn_polkit_session(
        self: &Arc<Self>,
        cookie: &str,
        username: &str,
        expected_prev_attempt: Option<u64>,
        rt: &tokio::runtime::Handle,
        initial_response: Option<SessionResponse>,
    ) -> Option<u64> {
        let phase = if initial_response.is_some() {
            SessionPhase::WaitingReply
        } else {
            SessionPhase::Starting
        };
        let prepared = {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut map = self
                .active_sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(entry) = st.prompts.iter_mut().find(|e| {
                e.prompt.cookie == cookie
                    && matches!(e.prompt.kind, PolkitPromptKind::Polkit)
                    && e.prompt.selected_identity == username
            }) else {
                if let Some(mut resp) = initial_response {
                    resp.secret.zeroize_now();
                    let _ = resp.reply_tx.send(Ok(SubmitOutcome::Cancelled));
                }
                return None;
            };
            if expected_prev_attempt.is_some_and(|prev| {
                entry.attempt_id != prev || map.get(cookie).is_some_and(|s| s.attempt_id != prev)
            }) {
                if let Some(mut resp) = initial_response {
                    resp.secret.zeroize_now();
                    let _ = resp.reply_tx.send(Ok(SubmitOutcome::Cancelled));
                }
                return None;
            }
            self.prepare_session_in_map(
                &mut map,
                entry,
                cookie.to_owned(),
                username.to_owned(),
                phase,
            )
        };
        let attempt_id = prepared.attempt_id;
        self.spawn_helper_task(prepared, initial_response, rt);
        Some(attempt_id)
    }

    fn take_session_response_tx_locked(
        map: &mut HashMap<String, ActiveSession>,
        cookie: &str,
        username: &str,
    ) -> Option<(u64, mpsc::Sender<SessionResponse>)> {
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
        session
            .response_tx
            .clone()
            .map(|tx| (session.attempt_id, tx))
    }

    fn prepare_polkit_submit(
        &self,
        cookie: &str,
        username: &str,
        secret: &mut SecretBytes,
    ) -> Result<SubmitDispatch, ServiceError> {
        let mut st = self
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(entry) = st.prompts.iter_mut().find(|e| {
            e.prompt.cookie == cookie && matches!(e.prompt.kind, PolkitPromptKind::Polkit)
        }) else {
            secret.zeroize_now();
            return Ok(SubmitDispatch::Cancelled);
        };
        let effective_user = if username.is_empty() {
            entry.prompt.selected_identity.clone()
        } else {
            username.to_owned()
        };
        if let Err(err) = validate_polkit_username(&effective_user, &entry.prompt.identities) {
            secret.zeroize_now();
            return Err(err);
        }
        let mut map = self
            .active_sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if entry.prompt.selected_identity != effective_user {
            entry.prompt.selected_identity = effective_user.clone();
            let prepared = self.prepare_session_in_map(
                &mut map,
                entry,
                cookie.to_owned(),
                effective_user,
                SessionPhase::WaitingReply,
            );
            return Ok(SubmitDispatch::Spawn { prepared });
        }
        if let Some((attempt_id, response_tx)) =
            Self::take_session_response_tx_locked(&mut map, cookie, &effective_user)
        {
            return Ok(SubmitDispatch::SendExisting {
                username: effective_user,
                attempt_id,
                response_tx,
            });
        }
        let prepared = self.prepare_session_in_map(
            &mut map,
            entry,
            cookie.to_owned(),
            effective_user,
            SessionPhase::WaitingReply,
        );
        Ok(SubmitDispatch::Spawn { prepared })
    }

    #[cfg(test)]
    pub(super) fn sync_selected_identity_for_submit(&self, cookie: &str, username: &str) -> bool {
        let displaced = {
            let mut st = self
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = st.prompts.iter_mut().find(|e| e.prompt.cookie == cookie)
                && entry.prompt.selected_identity != username
            {
                entry.prompt.selected_identity = username.to_owned();
                entry.attempt_id = 0;
                entry.had_prompt = false;
                entry.prompt.prompt_text = None;
                entry.prompt.echo_on = false;
                entry.prompt.info_message = None;
                entry.prompt.error_message = None;
                entry.prompt.status = PolkitPromptStatus::AwaitingInput;
                entry.prompt.session_active = false;
                Some(self.take_active_session_locked(cookie))
            } else {
                None
            }
        };
        if let Some(old) = displaced {
            cancel_session(old);
            true
        } else {
            false
        }
    }
}

impl PolkitAgent {
    fn submission_kind(
        &self,
        cookie: &str,
        secret: &mut SecretBytes,
    ) -> Result<PolkitPromptKind, ServiceError> {
        if let Err(err) = validate_polkit_cookie(cookie) {
            secret.zeroize_now();
            return Err(err);
        }

        let st = self
            .inner
            .state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        st.prompts
            .iter()
            .find(|e| e.prompt.cookie == cookie)
            .map(|e| e.prompt.kind.clone())
            .ok_or_else(|| {
                secret.zeroize_now();
                ServiceError::InvalidArgs(format!("unknown polkit prompt cookie: {cookie}"))
            })
    }

    async fn submit_drive_unlock(
        &self,
        cookie: &str,
        device: &str,
        mut secret: SecretBytes,
    ) -> Result<SubmitOutcome, ServiceError> {
        let (attempt_id, displaced, cancel_rx) = {
            let mut st = self
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(entry) = st.prompts.iter_mut().find(|e| {
                e.prompt.cookie == cookie
                    && matches!(e.prompt.kind, PolkitPromptKind::DriveUnlock { .. })
            }) else {
                secret.zeroize_now();
                return Ok(SubmitOutcome::Cancelled);
            };
            let attempt_id = self.inner.next_attempt_id();
            let (cancel_tx, cancel_rx) = oneshot::channel();
            let displaced = self
                .inner
                .active_sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(
                    cookie.to_owned(),
                    ActiveSession {
                        attempt_id,
                        username: String::new(),
                        phase: SessionPhase::WaitingReply,
                        cancel_tx: Some(cancel_tx),
                        response_tx: None,
                    },
                );
            apply_session_started(entry, attempt_id);
            (attempt_id, displaced, cancel_rx)
        };
        cancel_session(displaced);
        self.inner.notify();
        let mut guard = SubmitCancelGuard::new(&self.inner, cookie, attempt_id);
        let outcome = run_udisks_unlock(
            &self.inner.helpers.udisksctl_program,
            device,
            secret,
            cancel_rx,
        )
        .await;
        guard.disarm();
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
        let kind = self.submission_kind(cookie, &mut secret)?;

        if let PolkitPromptKind::DriveUnlock { device, .. } = kind {
            return self.submit_drive_unlock(cookie, &device, secret).await;
        }

        let dispatch = self
            .inner
            .prepare_polkit_submit(cookie, username, &mut secret)?;
        let (reply_tx, reply_rx) = oneshot::channel();
        let response = SessionResponse { secret, reply_tx };
        let rt = tokio::runtime::Handle::current();

        let attempt_id = match dispatch {
            SubmitDispatch::Cancelled => {
                let mut resp = response;
                resp.secret.zeroize_now();
                return Ok(SubmitOutcome::Cancelled);
            }
            SubmitDispatch::SendExisting {
                username: effective_user,
                attempt_id,
                response_tx,
            } => {
                let mut guard = SubmitCancelGuard::new(&self.inner, cookie, attempt_id);
                match response_tx.send(response).await {
                    Ok(()) => {
                        let out = reply_rx.await.unwrap_or(Ok(SubmitOutcome::Cancelled));
                        guard.disarm();
                        return out;
                    }
                    Err(send_err) => {
                        guard.disarm();
                        // Only respawn if this exact attempt is still current for the selected identity.
                        let Some(new_attempt_id) = self.inner.spawn_polkit_session(
                            cookie,
                            &effective_user,
                            Some(attempt_id),
                            &rt,
                            Some(send_err.0),
                        ) else {
                            return Ok(SubmitOutcome::Cancelled);
                        };
                        new_attempt_id
                    }
                }
            }
            SubmitDispatch::Spawn { prepared } => {
                let attempt_id = prepared.attempt_id;
                self.inner.spawn_helper_task(prepared, Some(response), &rt);
                attempt_id
            }
        };

        let mut guard = SubmitCancelGuard::new(&self.inner, cookie, attempt_id);
        let out = reply_rx.await.unwrap_or(Ok(SubmitOutcome::Cancelled));
        guard.disarm();
        out
    }

    pub fn restart_session(&self, cookie: &str) -> bool {
        let Some(rt) = self.inner.runtime_handle() else {
            return false;
        };
        let prepared = {
            let mut st = self
                .inner
                .state
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(entry) = st.prompts.front_mut() else {
                return false;
            };
            if entry.prompt.cookie != cookie {
                return false;
            }
            let Some((cookie_owned, username)) = validated_polkit_session_target(entry) else {
                return false;
            };
            let mut map = self
                .inner
                .active_sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let waiting_reply = map
                .get(cookie)
                .is_some_and(|s| s.phase == SessionPhase::WaitingReply);
            if waiting_reply {
                return false;
            }
            self.inner.prepare_session_in_map(
                &mut map,
                entry,
                cookie_owned,
                username,
                SessionPhase::Starting,
            )
        };
        self.inner.spawn_helper_task(prepared, None, &rt);
        true
    }
}
