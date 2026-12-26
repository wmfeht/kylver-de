// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_services::{PamAuthResult, SecretBuffer};
use serde::{Deserialize, Serialize};

pub const MAX_PASSWORD_CHARS: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LockPhase {
    Unlocked,
    Requesting,
    LockedPendingSurfaces,
    LockedSecure,
    Verifying,
    Failed { message: String, retry_count: u32 },
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockOutputRecord {
    pub output_id: u32,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub committed: bool,
    pub focused: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockStatusSnapshot {
    pub locked: bool,
    pub secure: bool,
    pub requested: bool,
    pub authenticating: bool,
    pub error: Option<String>,
    pub surfaces: Vec<LockOutputRecord>,
    #[serde(rename = "sessionLocked")]
    pub session_locked: bool,
    #[serde(rename = "passwordPam")]
    pub password_pam: bool,
    #[serde(rename = "failedAttempts")]
    pub failed_attempts: u32,
    #[serde(rename = "lastEvent")]
    pub last_event: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockRequestReply {
    Started,
    AlreadyLocked,
    MissingPam,
    Failed,
}

impl LockRequestReply {
    #[must_use]
    pub const fn as_ipc_str(self) -> &'static str {
        match self {
            Self::Started | Self::AlreadyLocked => "ok",
            Self::MissingPam => "missing-pam",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockAuthOutcome {
    Ignored,
    Unlock,
    Failed,
    LockedOut,
    Error,
}

pub struct LockStateMachine {
    phase: LockPhase,
    compositor_locked: bool,
    outputs: BTreeMap<u32, LockOutputRecord>,
    focused_output_id: Option<u32>,
    password: SecretBuffer,
    caps_lock: bool,
    pam_configured: bool,
    failed_attempts: u32,
    last_event: String,
    wake_count: u64,
}

impl LockStateMachine {
    #[must_use]
    pub fn new(pam_configured: bool) -> Self {
        Self {
            phase: LockPhase::Unlocked,
            compositor_locked: false,
            outputs: BTreeMap::new(),
            focused_output_id: None,
            password: SecretBuffer::new(),
            caps_lock: false,
            pam_configured,
            failed_attempts: 0,
            last_event: "init".to_owned(),
            wake_count: 0,
        }
    }

    #[must_use]
    pub const fn phase(&self) -> &LockPhase {
        &self.phase
    }

    pub fn set_pam_configured(&mut self, configured: bool) {
        self.pam_configured = configured;
    }

    #[must_use]
    pub const fn is_locked(&self) -> bool {
        matches!(
            self.phase,
            LockPhase::Requesting
                | LockPhase::LockedPendingSurfaces
                | LockPhase::LockedSecure
                | LockPhase::Verifying
                | LockPhase::Failed { .. }
        )
    }

    #[must_use]
    pub fn is_secure(&self) -> bool {
        self.compositor_locked
            && matches!(
                self.phase,
                LockPhase::LockedSecure | LockPhase::Verifying | LockPhase::Failed { .. }
            )
            && self.all_outputs_committed()
    }

    #[must_use]
    pub const fn is_authenticating(&self) -> bool {
        matches!(self.phase, LockPhase::Verifying)
    }

    #[must_use]
    pub fn password_char_count(&self) -> usize {
        self.password.char_count()
    }

    #[must_use]
    pub const fn caps_lock(&self) -> bool {
        self.caps_lock
    }

    #[must_use]
    pub const fn failed_attempts(&self) -> u32 {
        self.failed_attempts
    }

    #[must_use]
    pub fn error_message(&self) -> Option<&str> {
        match &self.phase {
            LockPhase::Failed { message, .. } | LockPhase::Error(message) => Some(message.as_str()),
            _ => None,
        }
    }

    #[must_use]
    pub fn primary_output_id(&self) -> Option<u32> {
        if let Some(focused) = self.focused_output_id
            && self.outputs.contains_key(&focused)
        {
            return Some(focused);
        }
        self.outputs.keys().next().copied()
    }

    #[must_use]
    pub const fn wake_count(&self) -> u64 {
        self.wake_count
    }

    #[must_use]
    pub const fn is_locked_reply(&self) -> &'static str {
        if self.is_locked() { "true" } else { "false" }
    }

    #[must_use]
    pub fn status_snapshot(&self) -> LockStatusSnapshot {
        let locked = self.is_locked();
        let secure = self.is_secure();
        let requested = locked;
        let authenticating = self.is_authenticating();
        let primary = self.primary_output_id();
        let surfaces = self
            .outputs
            .values()
            .map(|o| {
                let mut rec = o.clone();
                rec.focused = Some(rec.output_id) == primary;
                rec
            })
            .collect();

        LockStatusSnapshot {
            locked,
            secure,
            requested,
            authenticating,
            error: self.error_message().map(str::to_owned),
            surfaces,
            session_locked: self.compositor_locked,
            password_pam: self.pam_configured,
            failed_attempts: self.failed_attempts,
            last_event: self.last_event.clone(),
        }
    }

    #[must_use]
    pub fn status_json(&self) -> String {
        serde_json::to_string(&self.status_snapshot()).unwrap_or_else(|_| {
            r#"{"locked":false,"secure":false,"requested":false,"authenticating":false,"error":"serialization failed","surfaces":[]}"#
                .to_owned()
        })
    }

    pub fn request_lock(&mut self) -> LockRequestReply {
        if !self.pam_configured {
            self.last_event = "lock-denied: missing-pam".to_owned();
            return LockRequestReply::MissingPam;
        }
        if self.is_locked() {
            return LockRequestReply::AlreadyLocked;
        }

        self.reset_session();
        self.phase = LockPhase::Requesting;
        self.last_event = "lock-requested".to_owned();
        LockRequestReply::Started
    }

    pub fn on_compositor_locked(&mut self) {
        if !self.is_locked() {
            return;
        }
        self.compositor_locked = true;
        self.last_event = "compositor-locked".to_owned();
        self.reconcile_secure_phase();
    }

    pub fn on_compositor_finished(&mut self) {
        if !self.is_locked() {
            return;
        }
        let was_locked = self.compositor_locked;
        self.reset_session();
        if was_locked {
            self.phase = LockPhase::Unlocked;
            self.last_event = "compositor-finished".to_owned();
        } else {
            self.phase =
                LockPhase::Error("compositor rejected or finished lock before locking".to_owned());
            self.last_event = "compositor-finished-before-lock".to_owned();
        }
    }

    pub fn on_runtime_error(&mut self, message: impl Into<String>) {
        self.reset_session();
        self.phase = LockPhase::Error(message.into());
        self.last_event = "runtime-error".to_owned();
    }

    fn reset_session(&mut self) {
        self.password.clear();
        self.compositor_locked = false;
        self.failed_attempts = 0;
        for out in self.outputs.values_mut() {
            out.committed = false;
        }
    }

    pub fn on_surface_committed(&mut self, output_id: u32) {
        if let Some(output) = self.outputs.get_mut(&output_id) {
            output.committed = true;
        }
        self.last_event = format!("surface-committed:{output_id}");
        self.reconcile_secure_phase();
    }

    pub(super) fn register_output(&mut self, output: super::OutputInfo) {
        let super::OutputInfo {
            output_id,
            name,
            width,
            height,
        } = output;
        let entry = self
            .outputs
            .entry(output_id)
            .or_insert_with(|| LockOutputRecord {
                output_id,
                name: name.clone(),
                width,
                height,
                committed: false,
                focused: false,
            });
        entry.name = name;
        entry.width = width;
        entry.height = height;

        if self.focused_output_id.is_none() {
            self.focused_output_id = Some(output_id);
        }
        self.reconcile_secure_phase();
    }

    pub fn on_output_removed(&mut self, output_id: u32) {
        self.outputs.remove(&output_id);
        if self.focused_output_id == Some(output_id) {
            self.focused_output_id = self.outputs.keys().next().copied();
        }
        self.reconcile_secure_phase();
    }

    pub fn clear_outputs(&mut self) {
        self.outputs.clear();
        self.focused_output_id = None;
        self.reconcile_secure_phase();
    }

    pub fn on_output_focused(&mut self, output_id: u32) -> bool {
        if !self.outputs.contains_key(&output_id) {
            return false;
        }
        let prev = self.primary_output_id();
        self.focused_output_id = Some(output_id);
        self.primary_output_id() != prev
    }

    pub fn on_caps_lock_changed(&mut self, active: bool) -> bool {
        if self.caps_lock == active {
            return false;
        }
        self.caps_lock = active;
        true
    }

    pub fn on_char(&mut self, ch: char) -> bool {
        if !self.accepts_input() {
            return false;
        }
        if ch == '\0' || ch.is_control() {
            return false;
        }
        if self.password.char_count() >= MAX_PASSWORD_CHARS {
            return false;
        }
        if matches!(self.phase, LockPhase::Failed { .. }) {
            self.phase = self.input_phase();
        }
        self.password.push_char(ch);
        true
    }

    pub fn on_backspace(&mut self) -> bool {
        if !self.accepts_input() {
            return false;
        }
        self.password.pop_char()
    }

    pub fn on_clear(&mut self) -> bool {
        if !self.accepts_input() {
            return false;
        }
        let had_password = !self.password.is_empty();
        let had_failure = matches!(self.phase, LockPhase::Failed { .. });
        self.password.clear();
        if had_failure {
            self.phase = self.input_phase();
        }
        had_password || had_failure
    }

    fn input_phase(&self) -> LockPhase {
        if !self.compositor_locked {
            LockPhase::Requesting
        } else if self.all_outputs_committed() {
            LockPhase::LockedSecure
        } else {
            LockPhase::LockedPendingSurfaces
        }
    }

    #[must_use]
    pub fn on_submit(&mut self) -> Option<SecretBuffer> {
        if !self.accepts_input() || self.password.is_empty() {
            return None;
        }
        let secret = self.password.take_secret();
        self.phase = LockPhase::Verifying;
        self.last_event = "auth-verifying".to_owned();
        Some(secret)
    }

    pub fn on_pam_result(&mut self, result: PamAuthResult) -> LockAuthOutcome {
        if !matches!(self.phase, LockPhase::Verifying) {
            return LockAuthOutcome::Ignored;
        }
        self.password.clear();

        match result {
            PamAuthResult::Authenticated => {
                self.compositor_locked = false;
                self.failed_attempts = 0;
                for out in self.outputs.values_mut() {
                    out.committed = false;
                }
                self.phase = LockPhase::Unlocked;
                self.last_event = "unlocked".to_owned();
                LockAuthOutcome::Unlock
            }
            PamAuthResult::Denied { message } => {
                self.failed_attempts = self.failed_attempts.saturating_add(1);
                let msg = if message.trim().is_empty() {
                    format!("Authentication failed (attempt {})", self.failed_attempts)
                } else {
                    message
                };
                self.phase = LockPhase::Failed {
                    message: msg,
                    retry_count: self.failed_attempts,
                };
                self.last_event = "auth-denied".to_owned();
                LockAuthOutcome::Failed
            }
            PamAuthResult::LockedOut { message } => {
                self.failed_attempts = self.failed_attempts.saturating_add(1);
                let msg = if message.trim().is_empty() {
                    "Account temporarily locked".to_owned()
                } else {
                    message
                };
                self.phase = LockPhase::Failed {
                    message: msg,
                    retry_count: self.failed_attempts,
                };
                self.last_event = "auth-locked-out".to_owned();
                LockAuthOutcome::LockedOut
            }
            PamAuthResult::Error(message) => {
                self.failed_attempts = self.failed_attempts.saturating_add(1);
                let msg = if message.trim().is_empty() {
                    "Authentication error".to_owned()
                } else {
                    message
                };
                self.phase = LockPhase::Failed {
                    message: msg,
                    retry_count: self.failed_attempts,
                };
                self.last_event = "auth-error".to_owned();
                LockAuthOutcome::Error
            }
        }
    }

    pub fn on_wake(&mut self) -> bool {
        if !self.is_locked() {
            return false;
        }
        self.wake_count = self.wake_count.saturating_add(1);
        self.last_event = "wake".to_owned();
        true
    }

    #[must_use]
    pub fn wake_reply(&mut self) -> &'static str {
        if self.on_wake() { "ok" } else { "unlocked" }
    }

    fn accepts_input(&self) -> bool {
        self.compositor_locked
            && matches!(
                self.phase,
                LockPhase::LockedPendingSurfaces
                    | LockPhase::LockedSecure
                    | LockPhase::Failed { .. }
            )
    }

    fn all_outputs_committed(&self) -> bool {
        !self.outputs.is_empty() && self.outputs.values().all(|o| o.committed)
    }

    fn reconcile_secure_phase(&mut self) {
        if !self.compositor_locked {
            return;
        }
        match self.phase {
            LockPhase::Requesting | LockPhase::LockedPendingSurfaces => {
                if self.all_outputs_committed() {
                    self.phase = LockPhase::LockedSecure;
                    self.last_event = "secure".to_owned();
                } else {
                    self.phase = LockPhase::LockedPendingSurfaces;
                }
            }
            LockPhase::LockedSecure => {
                if !self.all_outputs_committed() {
                    self.phase = LockPhase::LockedPendingSurfaces;
                }
            }
            LockPhase::Verifying
            | LockPhase::Failed { .. }
            | LockPhase::Unlocked
            | LockPhase::Error(_) => {}
        }
    }
}
