// SPDX-License-Identifier: MIT

use std::sync::atomic::Ordering;

use tokio::sync::oneshot;

use super::helpers::{HelperRequest, run_polkit_helper, run_udisks_unlock};
use super::{
    PolkitAgent, PolkitPromptKind, PolkitPromptStatus, SecretBytes, ServiceError, SubmitOutcome,
    validate_polkit_cookie, validate_polkit_username,
};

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

    fn start_attempt(&self, cookie: &str) -> (u64, oneshot::Receiver<()>) {
        let attempt_id = self
            .inner
            .next_attempt_id
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let (cancel_tx, cancel_rx) = oneshot::channel();
        {
            let mut map = self
                .inner
                .active_cancels
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((_, prev)) = map.insert(cookie.to_owned(), (attempt_id, cancel_tx)) {
                let _ = prev.send(());
            }
        }
        (attempt_id, cancel_rx)
    }

    // Only remove our own attempt's cancel sender so an earlier cancelled submit() cannot
    // strip a newer in-flight submit()'s cancel handle or overwrite its Authenticating state.
    fn remove_attempt(&self, cookie: &str, attempt_id: u64) -> bool {
        let mut map = self
            .inner
            .active_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if map.get(cookie).is_some_and(|(id, _)| *id == attempt_id) {
            map.remove(cookie);
            true
        } else {
            false
        }
    }

    fn finish_attempt(
        &self,
        cookie: &str,
        attempt_id: u64,
        outcome: Result<SubmitOutcome, ServiceError>,
    ) -> Result<SubmitOutcome, ServiceError> {
        let still_current = self.remove_attempt(cookie, attempt_id);
        match outcome {
            Ok(SubmitOutcome::Succeeded) => {
                self.inner.complete_prompt_success(cookie);
                Ok(SubmitOutcome::Succeeded)
            }
            Ok(SubmitOutcome::Failed(msg)) => {
                if still_current {
                    self.inner
                        .mark_prompt_status(cookie, PolkitPromptStatus::Error(msg.clone()));
                }
                Ok(SubmitOutcome::Failed(msg))
            }
            Ok(SubmitOutcome::Cancelled) => Ok(SubmitOutcome::Cancelled),
            Err(err) => {
                if still_current {
                    self.inner
                        .mark_prompt_status(cookie, PolkitPromptStatus::Error(err.to_string()));
                }
                Err(err)
            }
        }
    }

    /// Submits credentials for `cookie`.
    ///
    /// - For Polkit prompts: spawns `polkit-agent-helper-1 <username>`, writes
    ///   `<cookie>\n<password>\n` to stdin, zeroizes password bytes immediately, and parses the
    ///   PAM line protocol (`PAM_PROMPT_ECHO_OFF` / `PAM_ERROR_MSG` / `SUCCESS` / `FAILURE`).
    ///   On `FAILURE`, keeps the prompt active in `Error(...)` state so the user can retry.
    /// - For `DriveUnlock` prompts: spawns
    ///   `udisksctl unlock --no-user-interaction --block-device=<device> --key-file /dev/stdin`,
    ///   writes passphrase ONLY on stdin (never argv), and zeroizes password bytes immediately.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if `cookie` or `username` is invalid, `cookie` is unknown, or
    /// spawning/reading the helper fails.
    pub async fn submit(
        &self,
        cookie: &str,
        username: &str,
        password: String,
    ) -> Result<SubmitOutcome, ServiceError> {
        let mut secret = SecretBytes::from_string(password);

        let (kind, effective_user) = self.submission_target(cookie, username, &mut secret)?;
        let (attempt_id, cancel_rx) = self.start_attempt(cookie);
        // Verify prompt is still queued AFTER inserting our cancel handle so a concurrent
        // cancel_prompt/cancel_all either removes our cancel handle or causes mark_prompt_status
        // to return false before we ever spawn a helper subprocess.
        if !self
            .inner
            .mark_prompt_status(cookie, PolkitPromptStatus::Authenticating)
        {
            self.remove_attempt(cookie, attempt_id);
            secret.zeroize_now();
            return Ok(SubmitOutcome::Cancelled);
        }

        let outcome = match kind {
            PolkitPromptKind::Polkit => {
                run_polkit_helper(
                    &self.inner.helpers.polkit_helper_program,
                    HelperRequest {
                        cookie,
                        username: &effective_user,
                    },
                    secret,
                    cancel_rx,
                )
                .await
            }
            PolkitPromptKind::DriveUnlock { device, .. } => {
                run_udisks_unlock(
                    &self.inner.helpers.udisksctl_program,
                    &device,
                    secret,
                    cancel_rx,
                )
                .await
            }
        };

        self.finish_attempt(cookie, attempt_id, outcome)
    }
}
