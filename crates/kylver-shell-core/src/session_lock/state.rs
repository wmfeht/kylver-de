// SPDX-License-Identifier: MIT

//! Lock lifecycle, output readiness and password entry.

use std::collections::BTreeMap;

use kylver_services::{PamAuthResult, SecretBuffer};
use serde::{Deserialize, Serialize};

/// Maximum number of password characters accepted in a single entry attempt.
pub const MAX_PASSWORD_CHARS: usize = 256;

/// Lifecycle phase of the native session locker state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LockPhase {
    /// Session is unlocked and no lock request is active.
    Unlocked,
    /// Lock has been requested; awaiting compositor `ext_session_lock_v1::Event::Locked`.
    Requesting,
    /// Compositor confirmed lock, awaiting first buffer commit on every connected output.
    LockedPendingSurfaces,
    /// Compositor confirmed lock AND all connected outputs have committed rendered frames.
    LockedSecure,
    /// PAM authentication worker is actively verifying submitted credentials.
    Verifying,
    /// Last authentication attempt failed (wrong password, faillock lockout, or PAM error).
    Failed {
        /// Human-readable error or lockout message displayed to the user.
        message: String,
        /// Consecutive failed attempt count during this lock session.
        retry_count: u32,
    },
    /// Lock attempt failed (e.g. compositor denied lock via `Finished` before `Locked`).
    Error(String),
}

/// Per-output surface readiness record tracked by [`LockStateMachine`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockOutputRecord {
    /// Wayland registry global name (`wl_output` ID).
    pub output_id: u32,
    /// Connector or display name reported by `wl_output.name`.
    pub name: String,
    /// Configured or reported logical output width in pixels.
    pub width: u32,
    /// Configured or reported logical output height in pixels.
    pub height: u32,
    /// `true` once at least one lock-surface frame has been committed for this output.
    pub committed: bool,
    /// `true` if this output currently displays the interactive password auth card.
    pub focused: bool,
}

/// JSON-serializable lock readiness and diagnostics payload exposed to IPC and Luau `shell.lock`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockStatusSnapshot {
    /// `true` whenever a lock is requested, pending surfaces, secure, verifying, or failed.
    pub locked: bool,
    /// `true` ONLY when compositor `Locked` was received AND all outputs committed frames.
    pub secure: bool,
    /// `true` while a lock session is requested or active.
    pub requested: bool,
    /// `true` while PAM verification is currently executing on the worker thread.
    pub authenticating: bool,
    /// Latest failure or runtime error message, if any.
    pub error: Option<String>,
    /// Per-output lock surface commit and focus records.
    pub surfaces: Vec<LockOutputRecord>,
    /// Whether the compositor has emitted `ext_session_lock_v1::Event::Locked`.
    #[serde(rename = "sessionLocked")]
    pub session_locked: bool,
    /// Whether a Linux-PAM policy service is configured on this host.
    #[serde(rename = "passwordPam")]
    pub password_pam: bool,
    /// Consecutive failed authentication attempts in the current lock session.
    #[serde(rename = "failedAttempts")]
    pub failed_attempts: u32,
    /// Short diagnostic label describing the latest state machine transition.
    #[serde(rename = "lastEvent")]
    pub last_event: String,
}

/// Result of calling [`LockStateMachine::request_lock`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockRequestReply {
    /// New lock transition started.
    Started,
    /// Session was already locked or locking (idempotent).
    AlreadyLocked,
    /// PAM password configuration is unavailable (`"missing-pam"`).
    MissingPam,
    /// Lock startup failed before acquiring the Wayland session lock (`"failed"`).
    Failed,
}

impl LockRequestReply {
    /// Wire reply string for IPC lock callers.
    #[must_use]
    pub const fn as_ipc_str(self) -> &'static str {
        match self {
            Self::Started | Self::AlreadyLocked => "ok",
            Self::MissingPam => "missing-pam",
            Self::Failed => "failed",
        }
    }
}

/// High-level action resulting from applying a [`PamAuthResult`] to [`LockStateMachine`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockAuthOutcome {
    /// State machine was not verifying; result ignored.
    Ignored,
    /// Authentication succeeded; caller MUST send `ext_session_lock_v1::unlock_and_destroy`.
    Unlock,
    /// Credentials were denied; stay locked and show failure feedback.
    Failed,
    /// Account is locked out (e.g. `pam_faillock`); stay locked and show lockout message.
    LockedOut,
    /// PAM returned an internal error; stay locked and show error message.
    Error,
}

/// Pure, headless-testable session lock state machine.
///
/// Guarantees that [`Self::is_secure`] never returns `true` until BOTH:
/// 1. [`Self::on_compositor_locked`] has been called (`ext_session_lock_v1::Event::Locked`), AND
/// 2. every known output has committed a rendered lock surface frame via
///    [`Self::on_surface_committed`] (with at least one output present).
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
    /// Creates a new unlocked [`LockStateMachine`].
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

    /// Returns the current [`LockPhase`].
    #[must_use]
    pub const fn phase(&self) -> &LockPhase {
        &self.phase
    }

    /// Updates whether PAM password authentication is configured on the host.
    pub fn set_pam_configured(&mut self, configured: bool) {
        self.pam_configured = configured;
    }

    /// Returns `true` whenever a lock is requested or active.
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

    /// Returns `true` ONLY when compositor `Event::Locked` has been received AND every known
    /// output has committed at least one rendered lock surface frame.
    #[must_use]
    pub fn is_secure(&self) -> bool {
        self.compositor_locked
            && matches!(
                self.phase,
                LockPhase::LockedSecure | LockPhase::Verifying | LockPhase::Failed { .. }
            )
            && self.all_outputs_committed()
    }

    /// Returns `true` when PAM authentication is currently in flight.
    #[must_use]
    pub const fn is_authenticating(&self) -> bool {
        matches!(self.phase, LockPhase::Verifying)
    }

    /// Returns the number of entered password characters (for rendering masked dots).
    #[must_use]
    pub fn password_char_count(&self) -> usize {
        self.password.char_count()
    }

    /// Returns whether Caps Lock is currently active.
    #[must_use]
    pub const fn caps_lock(&self) -> bool {
        self.caps_lock
    }

    /// Returns the number of consecutive failed auth attempts during this lock session.
    #[must_use]
    pub const fn failed_attempts(&self) -> u32 {
        self.failed_attempts
    }

    /// Returns the currently displayed error/lockout message, if any.
    #[must_use]
    pub fn error_message(&self) -> Option<&str> {
        match &self.phase {
            LockPhase::Failed { message, .. } | LockPhase::Error(message) => Some(message.as_str()),
            _ => None,
        }
    }

    /// Returns the output ID that should display the interactive password card.
    #[must_use]
    pub fn primary_output_id(&self) -> Option<u32> {
        if let Some(focused) = self.focused_output_id
            && self.outputs.contains_key(&focused)
        {
            return Some(focused);
        }
        self.outputs.keys().next().copied()
    }

    /// Returns how many times [`Self::on_wake`] fired while locked.
    #[must_use]
    pub const fn wake_count(&self) -> u64 {
        self.wake_count
    }

    /// Returns `"true"` if locked or locking, `"false"` otherwise.
    #[must_use]
    pub const fn is_locked_reply(&self) -> &'static str {
        if self.is_locked() { "true" } else { "false" }
    }

    /// Builds a structured [`LockStatusSnapshot`].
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

    /// Serializes [`Self::status_snapshot`] to JSON.
    #[must_use]
    pub fn status_json(&self) -> String {
        serde_json::to_string(&self.status_snapshot()).unwrap_or_else(|_| {
            r#"{"locked":false,"secure":false,"requested":false,"authenticating":false,"error":"serialization failed","surfaces":[]}"#
                .to_owned()
        })
    }

    /// Requests a session lock transition (`Unlocked | Error -> Requesting`).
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

    /// Records `ext_session_lock_v1::Event::Locked` from the Wayland compositor.
    pub fn on_compositor_locked(&mut self) {
        if !self.is_locked() {
            return;
        }
        self.compositor_locked = true;
        self.last_event = "compositor-locked".to_owned();
        self.reconcile_secure_phase();
    }

    /// Records `ext_session_lock_v1::Event::Finished` from the Wayland compositor.
    ///
    /// - No-op if the session is already unlocked or in an error state.
    /// - If received before `Event::Locked`, transitions cleanly to [`LockPhase::Error`].
    /// - If received after `Event::Locked`, cleans up and transitions to [`LockPhase::Unlocked`].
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

    /// Records a fatal runtime/protocol error (for example missing `ext_session_lock_manager_v1`).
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

    /// Records that `output_id` committed a rendered lock-surface frame in response to `configure`.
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

    /// Removes a disconnected `wl_output` and re-evaluates surface readiness.
    pub fn on_output_removed(&mut self, output_id: u32) {
        self.outputs.remove(&output_id);
        if self.focused_output_id == Some(output_id) {
            self.focused_output_id = self.outputs.keys().next().copied();
        }
        self.reconcile_secure_phase();
    }

    /// Clears all tracked `wl_output` records (called at Wayland lock session start and teardown).
    pub fn clear_outputs(&mut self) {
        self.outputs.clear();
        self.focused_output_id = None;
        self.reconcile_secure_phase();
    }

    /// Moves interactive auth-card focus to `output_id` (e.g. when pointer enters another monitor).
    /// Returns `true` if the active primary output changed.
    pub fn on_output_focused(&mut self, output_id: u32) -> bool {
        if !self.outputs.contains_key(&output_id) {
            return false;
        }
        let prev = self.primary_output_id();
        self.focused_output_id = Some(output_id);
        self.primary_output_id() != prev
    }

    /// Updates Caps Lock indicator state. Returns `true` if the value changed.
    pub fn on_caps_lock_changed(&mut self, active: bool) -> bool {
        if self.caps_lock == active {
            return false;
        }
        self.caps_lock = active;
        true
    }

    /// Handles a printable Unicode character typed on the lock screen.
    /// Returns `true` if visible state changed and requires repaint.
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

    /// Removes the last entered UTF-8 password character (zeroizing its bytes).
    /// Returns `true` if visible state changed.
    pub fn on_backspace(&mut self) -> bool {
        if !self.accepts_input() {
            return false;
        }
        self.password.pop_char()
    }

    /// Clears and zeroizes the entered password (`Escape` / `Ctrl+U`).
    /// Returns `true` if visible state changed.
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

    /// Submits the entered password for asynchronous PAM verification.
    ///
    /// Ignores empty submissions and duplicate Enter presses while already [`LockPhase::Verifying`].
    /// Returns `Some(SecretBuffer)` containing the moved password bytes (leaving internal input
    /// empty).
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

    /// Applies the completed [`PamAuthResult`] from the PAM worker thread.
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

    /// Handles a lock wake notification (e.g. lid open or display wake).
    /// Returns `true` if locked (caller should repaint surfaces).
    pub fn on_wake(&mut self) -> bool {
        if !self.is_locked() {
            return false;
        }
        self.wake_count = self.wake_count.saturating_add(1);
        self.last_event = "wake".to_owned();
        true
    }

    /// Returns `"ok"` if locked after wake, `"unlocked"` otherwise.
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
