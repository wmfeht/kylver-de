// SPDX-License-Identifier: MIT

//! Built-in `kylver-shell --locker` crash-resilient supervisor for `ext-session-lock-v1`.
//!
//! Whenever the compositor enters [`SessionLockPhase::Locking`] or
//! [`SessionLockPhase::LockedCrashed`] without a live `ext_session_lock_v1` client,
//! [`LockerSupervisor`] spawns an isolated GPU-free `kylver-shell --locker` process connected over
//! `WAYLAND_DISPLAY`, reaps exited children non-blockingly via `try_wait()`, and respawns failed
//! or crashed lockers with bounded exponential backoff (`200 ms`, `500 ms`, `1 s`, `2 s`, capped
//! at `3 s`).
//!
//! Backoff state resets automatically once a locker confirms [`SessionLockPhase::Locked`] with a
//! live `ext_session_lock_v1` client or once the session returns to [`SessionLockPhase::Unlocked`].

use std::{
    path::{Path, PathBuf},
    process::{Child, ExitStatus, Stdio},
    time::{Duration, Instant},
};

use kylver_core::SessionLockPhase;
use rustix::process::{Pid, Signal, kill_process};
use tracing::{debug, info, warn};

use crate::{shell_protocol::resolve_shell_binary, state::KylverState};

/// Polling interval while waiting for a `SIGTERM`'d locker child to exit during shutdown.
const SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Default bounded backoff ladder (`200 ms`, `500 ms`, `1 s`, `2 s`, capped at `3 s`).
pub const DEFAULT_LOCKER_BACKOFF_SCHEDULE: [Duration; 5] = [
    Duration::from_millis(200),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(3),
];

/// Default sustained lock-secure duration required before resetting exponential backoff state
/// while the session remains locked (`5 s`).
pub const DEFAULT_LOCKER_HEALTHY_RESET_WINDOW: Duration = Duration::from_secs(5);

/// Default deadline for a newly spawned supervised `kylver-shell --locker` child to commit valid
/// lock surfaces across all active outputs (`is_session_lock_secure() == true`) before the
/// supervisor treats it as wedged, terminates it, and respawns with bounded backoff (`10 s`).
pub const DEFAULT_LOCKER_UNHEALTHY_COMMIT_TIMEOUT: Duration = Duration::from_secs(10);

/// Pure backoff and respawn timing policy governing [`LockerSupervisor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockerSupervisorPolicy {
    /// Ordered bounded backoff schedule indexed by 1-based failure attempt (attempts past the end
    /// clamp to the final entry).
    pub backoff_schedule: [Duration; 5],
    /// Minimum continuous duration a live `ext_session_lock_v1` client must remain lock-secure
    /// (`is_lock_secure == true`) while locked before consecutive failure backoff resets to `0`.
    pub healthy_reset_window: Duration,
    /// Maximum continuous duration a supervised locker child may remain alive while locked
    /// without achieving `is_lock_secure == true` before being terminated and respawned.
    pub unhealthy_commit_timeout: Duration,
}

impl Default for LockerSupervisorPolicy {
    fn default() -> Self {
        Self {
            backoff_schedule: DEFAULT_LOCKER_BACKOFF_SCHEDULE,
            healthy_reset_window: DEFAULT_LOCKER_HEALTHY_RESET_WINDOW,
            unhealthy_commit_timeout: DEFAULT_LOCKER_UNHEALTHY_COMMIT_TIMEOUT,
        }
    }
}

impl LockerSupervisorPolicy {
    /// Returns the bounded retry backoff delay for a 1-based failure `attempt`.
    ///
    /// With [`Self::default`], this produces `200 ms`, `500 ms`, `1 s`, `2 s`, `3 s`, `3 s`, ...
    #[must_use]
    pub fn backoff_for_attempt(&self, attempt: u32) -> Duration {
        let idx = usize::try_from(attempt.saturating_sub(1))
            .unwrap_or(usize::MAX)
            .min(self.backoff_schedule.len().saturating_sub(1));
        self.backoff_schedule[idx]
    }
}

/// Live supervision status of the built-in `kylver-shell --locker` child process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockerSupervisorStatus {
    /// No built-in locker child is running and no backoff retry is pending.
    Idle,
    /// A built-in `kylver-shell --locker` child process is currently running.
    Running {
        /// OS process ID of the running locker child.
        pid: u32,
    },
    /// Previous locker exited or failed to spawn while locked; waiting until `restart_at` to spawn
    /// a replacement.
    BackoffPending {
        /// 1-based consecutive failure counter for the current lock episode.
        attempt: u32,
        /// Monotonic timestamp when the next spawn attempt becomes due.
        restart_at: Instant,
    },
    /// Supervisor has been shut down and will not spawn additional processes.
    ShuttingDown,
}

impl LockerSupervisorStatus {
    /// Returns a concise diagnostic string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running { .. } => "running",
            Self::BackoffPending { .. } => "backoff",
            Self::ShuttingDown => "shutting-down",
        }
    }
}

/// Pure decision returned by [`LockerSupervisorTracker::evaluate`] without performing OS I/O.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockerDecision {
    /// Keep current state unchanged.
    Idle,
    /// Spawn a fresh `kylver-shell --locker` child immediately.
    SpawnNow,
    /// Wait until the scheduled backoff deadline expires before spawning.
    WaitBackoff {
        /// 1-based consecutive failure counter.
        attempt: u32,
        /// Remaining time until the backoff deadline at `now`.
        remaining: Duration,
    },
}

/// Outcome reported by [`LockerSupervisor::poll`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockerPollOutcome {
    /// No supervision state transition occurred on this tick.
    Unchanged,
    /// A fresh `kylver-shell --locker` child process was spawned.
    Spawned {
        /// OS process ID of the spawned locker child.
        pid: u32,
        /// Cumulative number of built-in locker spawns during this compositor session.
        spawn_count: u32,
    },
    /// A locker child exited or failed to spawn while the session remained locked without an
    /// active lock client, so a bounded backoff retry was scheduled.
    ScheduledRetry {
        /// 1-based consecutive failure counter.
        attempt: u32,
        /// Scheduled delay before the next spawn attempt.
        backoff: Duration,
    },
    /// Previously running locker child exited cleanly once the session unlocked or handed off to a
    /// live lock client.
    ReapedClean,
}

/// Pure clock-injected decision state machine backing [`LockerSupervisor`].
#[derive(Debug, Clone)]
pub struct LockerSupervisorTracker {
    policy: LockerSupervisorPolicy,
    status: LockerSupervisorStatus,
    consecutive_failures: u32,
    spawn_count: u32,
    secure_since: Option<Instant>,
    unsecure_since: Option<Instant>,
    shutting_down: bool,
}

impl LockerSupervisorTracker {
    /// Creates a new tracker governed by `policy`.
    #[must_use]
    pub const fn new(policy: LockerSupervisorPolicy) -> Self {
        Self {
            policy,
            status: LockerSupervisorStatus::Idle,
            consecutive_failures: 0,
            spawn_count: 0,
            secure_since: None,
            unsecure_since: None,
            shutting_down: false,
        }
    }

    /// Returns the configured [`LockerSupervisorPolicy`].
    #[must_use]
    pub const fn policy(&self) -> LockerSupervisorPolicy {
        self.policy
    }

    /// Returns the live [`LockerSupervisorStatus`].
    #[must_use]
    pub const fn status(&self) -> LockerSupervisorStatus {
        self.status
    }

    /// Returns the consecutive failure count in the current lock episode.
    #[must_use]
    pub const fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }

    /// Returns the cumulative number of built-in locker spawns in this session.
    #[must_use]
    pub const fn spawn_count(&self) -> u32 {
        self.spawn_count
    }

    /// Returns `true` when `phase` requires the built-in locker supervisor to ensure a locker is
    /// present given `has_live_lock_client`.
    #[must_use]
    pub const fn needs_locker(phase: SessionLockPhase, has_live_lock_client: bool) -> bool {
        if has_live_lock_client {
            return false;
        }
        matches!(
            phase,
            SessionLockPhase::Locking | SessionLockPhase::LockedCrashed
        )
    }

    /// Decides whether an exited supervised locker child should count as a crash failure (entering
    /// exponential backoff) vs a clean exit.
    ///
    /// When `phase == SessionLockPhase::Locked && has_live_lock_client`, if the active
    /// `ext_session_lock_v1` client belongs to a different PID than the exited child (e.g. a
    /// third-party locker such as `swaylock` already holds the lock), the exit is treated as clean
    /// rather than a failure. Otherwise, any exit while a locker is required or any non-zero exit
    /// while locked counts as a failure even if Wayland socket EOF has not yet been dispatched.
    #[must_use]
    pub fn should_treat_child_exit_as_failure(
        phase: SessionLockPhase,
        has_live_lock_client: bool,
        exited_pid: u32,
        exit_success: bool,
        active_lock_client_pid: Option<u32>,
    ) -> bool {
        let handed_off_to_other_locker = phase == SessionLockPhase::Locked
            && has_live_lock_client
            && active_lock_client_pid.is_some_and(|active_pid| active_pid != exited_pid);
        if handed_off_to_other_locker {
            return false;
        }
        Self::needs_locker(phase, has_live_lock_client)
            || (phase != SessionLockPhase::Unlocked && !exit_success)
    }

    /// Resets exponential backoff state immediately on [`SessionLockPhase::Unlocked`], or once a
    /// live `ext_session_lock_v1` client has remained lock-secure (`is_lock_secure == true`)
    /// continuously for at least [`LockerSupervisorPolicy::healthy_reset_window`].
    ///
    /// Also tracks how long a running supervised locker child has remained locked without
    /// committing valid lock surfaces (`!is_lock_secure`) when `watchdog_eligible` is `true`
    /// (at least one active independent output exists and the supervised child owns or has yet to
    /// acquire the lock), clearing the timer immediately otherwise so output hot-unplug or
    /// third-party lock handoff never triggers a zero-duration busy loop or premature kill.
    pub fn sync_healthy_lock_state(
        &mut self,
        phase: SessionLockPhase,
        has_live_lock_client: bool,
        is_lock_secure: bool,
        has_running_child: bool,
        watchdog_eligible: bool,
        now: Instant,
    ) {
        if self.shutting_down {
            return;
        }
        if phase == SessionLockPhase::Unlocked {
            self.reset_backoff(has_running_child);
            self.secure_since = None;
            self.unsecure_since = None;
            return;
        }
        let awaiting_commit = has_running_child && !is_lock_secure;
        if awaiting_commit && watchdog_eligible {
            let _ = self.unsecure_since.get_or_insert(now);
        } else {
            self.unsecure_since = None;
        }
        let confirmed = phase == SessionLockPhase::Locked && has_live_lock_client;
        self.track_secure_window(confirmed && is_lock_secure, has_running_child, now);
    }

    fn track_secure_window(&mut self, secure: bool, has_running_child: bool, now: Instant) {
        if secure {
            let since = *self.secure_since.get_or_insert(now);
            if now.saturating_duration_since(since) >= self.policy.healthy_reset_window {
                self.reset_backoff(has_running_child);
            }
        } else {
            self.secure_since = None;
        }
    }

    fn reset_backoff(&mut self, has_running_child: bool) {
        self.consecutive_failures = 0;
        if !has_running_child {
            self.status = LockerSupervisorStatus::Idle;
        }
    }

    /// Returns `true` when a supervised locker child has remained alive while locked without
    /// achieving `is_lock_secure == true` for at least
    /// [`LockerSupervisorPolicy::unhealthy_commit_timeout`].
    #[must_use]
    pub fn is_running_child_unhealthy(
        &self,
        has_running_child: bool,
        is_lock_secure: bool,
        now: Instant,
    ) -> bool {
        if self.shutting_down || !has_running_child {
            return false;
        }
        if is_lock_secure {
            return false;
        }
        self.unsecure_since.is_some_and(|since| {
            now.saturating_duration_since(since) >= self.policy.unhealthy_commit_timeout
        })
    }

    /// Records a successfully spawned locker child process.
    pub fn note_spawned(&mut self, pid: u32) -> LockerPollOutcome {
        self.spawn_count = self.spawn_count.saturating_add(1);
        self.unsecure_since = None;
        self.status = LockerSupervisorStatus::Running { pid };
        LockerPollOutcome::Spawned {
            pid,
            spawn_count: self.spawn_count,
        }
    }

    /// Records that a running child exited cleanly when no locker is required anymore (session
    /// unlocked or another live lock client owns the lock).
    pub fn note_clean_exit(&mut self) -> LockerPollOutcome {
        if self.shutting_down {
            self.status = LockerSupervisorStatus::ShuttingDown;
            self.secure_since = None;
            self.unsecure_since = None;
            return LockerPollOutcome::ReapedClean;
        }
        self.consecutive_failures = 0;
        self.secure_since = None;
        self.unsecure_since = None;
        self.status = LockerSupervisorStatus::Idle;
        LockerPollOutcome::ReapedClean
    }

    /// Records that a locker child exited or failed to spawn while a locker is still required,
    /// scheduling the next bounded backoff retry.
    pub fn record_failure(&mut self, now: Instant) -> LockerPollOutcome {
        if self.shutting_down {
            self.status = LockerSupervisorStatus::ShuttingDown;
            self.secure_since = None;
            self.unsecure_since = None;
            return LockerPollOutcome::Unchanged;
        }
        self.secure_since = None;
        self.unsecure_since = None;
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        let attempt = self.consecutive_failures;
        let backoff = self.policy.backoff_for_attempt(attempt);
        let restart_at = now.checked_add(backoff).unwrap_or(now);
        self.status = LockerSupervisorStatus::BackoffPending {
            attempt,
            restart_at,
        };
        LockerPollOutcome::ScheduledRetry { attempt, backoff }
    }

    /// Evaluates what action the supervisor should take at monotonic time `now` given the current
    /// session lock phase, whether a live `ext_session_lock_v1` client is connected, and whether a
    /// supervised child process is currently alive.
    #[must_use]
    pub fn evaluate(
        &self,
        phase: SessionLockPhase,
        has_live_lock_client: bool,
        has_running_child: bool,
        now: Instant,
    ) -> LockerDecision {
        if self.shutting_down || has_running_child {
            return LockerDecision::Idle;
        }
        if !Self::needs_locker(phase, has_live_lock_client) {
            return LockerDecision::Idle;
        }

        match self.status {
            LockerSupervisorStatus::BackoffPending {
                attempt,
                restart_at,
            } => {
                if now >= restart_at {
                    LockerDecision::SpawnNow
                } else {
                    LockerDecision::WaitBackoff {
                        attempt,
                        remaining: restart_at.saturating_duration_since(now),
                    }
                }
            }
            LockerSupervisorStatus::Idle | LockerSupervisorStatus::Running { .. } => {
                LockerDecision::SpawnNow
            }
            LockerSupervisorStatus::ShuttingDown => LockerDecision::Idle,
        }
    }

    /// Returns the remaining duration until a pending backoff retry or unhealthy-commit watchdog
    /// deadline expires, if any.
    #[must_use]
    pub fn next_deadline(&self, now: Instant) -> Option<Duration> {
        match self.status {
            LockerSupervisorStatus::BackoffPending { restart_at, .. } => {
                Some(restart_at.saturating_duration_since(now))
            }
            LockerSupervisorStatus::Running { .. } => self.unsecure_since.map(|since| {
                self.policy
                    .unhealthy_commit_timeout
                    .saturating_sub(now.saturating_duration_since(since))
            }),
            LockerSupervisorStatus::Idle | LockerSupervisorStatus::ShuttingDown => None,
        }
    }

    /// Marks the tracker as shutting down, suppressing all future spawns.
    pub fn mark_shutdown(&mut self) {
        self.shutting_down = true;
        self.secure_since = None;
        self.unsecure_since = None;
        self.status = LockerSupervisorStatus::ShuttingDown;
    }
}

/// Supervises the out-of-process built-in `kylver-shell --locker` child process for
/// `ext-session-lock-v1`, reaping children non-blockingly and respawning on crash with bounded
/// exponential backoff.
pub struct LockerSupervisor {
    tracker: LockerSupervisorTracker,
    binary_hint: Option<PathBuf>,
    extra_args: Vec<String>,
    child: Option<Child>,
}

struct LockSnapshot {
    phase: SessionLockPhase,
    live: bool,
    secure: bool,
    client_pid: Option<u32>,
    now: Instant,
}

impl LockSnapshot {
    fn poll(state: &mut KylverState, now: Instant) -> Self {
        let _ = state.poll_session_lock();
        let phase = state.core.session_lock_phase();
        let client = state.session_lock.active_client_id();
        let live = client.is_some();
        let secure = state.is_session_lock_secure();
        let client_pid = client
            .and_then(|cid| {
                state
                    .display_handle
                    .backend_handle()
                    .get_client_credentials(cid)
                    .ok()
            })
            .and_then(|creds| u32::try_from(creds.pid).ok());
        Self {
            phase,
            live,
            secure,
            client_pid,
            now,
        }
    }
}

impl LockerSupervisor {
    /// Creates a new locker supervisor with an optional explicit `kylver-shell` binary hint and
    /// explicit [`LockerSupervisorPolicy`].
    #[must_use]
    pub fn new(binary_hint: Option<PathBuf>, policy: LockerSupervisorPolicy) -> Self {
        Self {
            tracker: LockerSupervisorTracker::new(policy),
            binary_hint,
            extra_args: Vec::new(),
            child: None,
        }
    }

    /// Creates a new locker supervisor using [`LockerSupervisorPolicy::default`].
    #[must_use]
    pub fn with_defaults(binary_hint: Option<PathBuf>) -> Self {
        Self::new(binary_hint, LockerSupervisorPolicy::default())
    }

    /// Appends additional CLI flags passed to `kylver-shell --locker` (for example
    /// `--no-watchers` in isolated integration tests).
    #[must_use]
    pub fn with_extra_args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.extra_args.extend(args.into_iter().map(Into::into));
        self
    }

    /// Returns the configured [`LockerSupervisorPolicy`].
    #[must_use]
    pub const fn policy(&self) -> LockerSupervisorPolicy {
        self.tracker.policy()
    }

    /// Returns the live [`LockerSupervisorStatus`].
    #[must_use]
    pub const fn status(&self) -> LockerSupervisorStatus {
        self.tracker.status()
    }

    /// Returns the cumulative number of built-in locker spawns in this session.
    #[must_use]
    pub const fn spawn_count(&self) -> u32 {
        self.tracker.spawn_count()
    }

    /// Returns the OS process ID of the currently supervised locker child, if running.
    #[must_use]
    pub fn child_pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// Returns the remaining duration until a pending backoff retry expires, so event loops
    /// (`drm.rs`, `nested.rs`) wake cleanly without busy-polling.
    #[must_use]
    pub fn next_deadline(&self, now: Instant) -> Option<Duration> {
        self.tracker.next_deadline(now)
    }

    /// Polls session lock liveness, reaps any exited locker child non-blockingly via `try_wait()`,
    /// resets backoff when unlocked or confirmed locked, and spawns/respawns `kylver-shell --locker`
    /// whenever `SessionLockPhase::{Locking, LockedCrashed}` lacks a live lock client.
    pub fn poll(
        &mut self,
        state: &mut KylverState,
        socket_name: &str,
        extra_env: &[(String, String)],
        now: Instant,
    ) -> LockerPollOutcome {
        let lock = LockSnapshot::poll(state, now);
        if let Some(exit) = self.reap_child() {
            return self.handle_exit(state, &lock, exit);
        }

        let has_active_outputs = state.outputs.iter().any(|out| out.is_independent());
        if self.sync_watchdog(&lock, has_active_outputs)
            && let Some(mut child) = self.child.take()
        {
            let pid = child.id();
            warn!(
                pid,
                phase = lock.phase.as_str(),
                timeout_ms = self.tracker.policy().unhealthy_commit_timeout.as_millis(),
                "supervised kylver-shell --locker failed to commit lock surfaces within timeout; terminating and scheduling respawn"
            );
            terminate_child(&mut child, Duration::from_millis(250));
            let _ = state.poll_session_lock();
            let outcome = self.tracker.record_failure(now);
            state.needs_redraw = true;
            return outcome;
        }

        match self
            .tracker
            .evaluate(lock.phase, lock.live, self.child.is_some(), now)
        {
            LockerDecision::Idle | LockerDecision::WaitBackoff { .. } => {
                LockerPollOutcome::Unchanged
            }
            LockerDecision::SpawnNow => {
                let result = spawn_locker_process(
                    self.binary_hint.as_deref(),
                    &self.extra_args,
                    socket_name,
                    extra_env,
                );
                let outcome = self.handle_spawn(result, &lock, has_active_outputs);
                state.needs_redraw = true;
                outcome
            }
        }
    }

    fn reap_child(&mut self) -> Option<(u32, ExitStatus)> {
        // Always reap exited child processes non-blockingly so zombies never accumulate.
        let mut child_exited = None;
        if let Some(child) = self.child.as_mut() {
            match child.try_wait() {
                Ok(Some(exit_status)) => {
                    let pid = child.id();
                    self.child = None;
                    child_exited = Some((pid, exit_status));
                }
                Ok(None) => {}
                Err(err) => {
                    let pid = child.id();
                    warn!(pid, error = %err, "failed to poll kylver-shell --locker child status");
                }
            }
        }

        child_exited
    }

    fn handle_exit(
        &mut self,
        state: &mut KylverState,
        lock: &LockSnapshot,
        (pid, exit_status): (u32, ExitStatus),
    ) -> LockerPollOutcome {
        let treat_as_failure = LockerSupervisorTracker::should_treat_child_exit_as_failure(
            lock.phase,
            lock.live,
            pid,
            exit_status.success(),
            lock.client_pid,
        );
        if treat_as_failure {
            warn!(
                pid,
                status = %exit_status,
                phase = lock.phase.as_str(),
                "kylver-shell --locker exited while session remains locked; scheduling backoff respawn"
            );
            let outcome = self.tracker.record_failure(lock.now);
            state.needs_redraw = true;
            return outcome;
        }
        debug!(
            pid,
            status = %exit_status,
            phase = lock.phase.as_str(),
            active_lock_client_pid = ?lock.client_pid,
            "reaped exited kylver-shell --locker child"
        );
        self.tracker.note_clean_exit()
    }

    fn sync_watchdog(&mut self, lock: &LockSnapshot, has_active_outputs: bool) -> bool {
        let child_owns_or_no_lock =
            lock.client_pid.is_none() || lock.client_pid == self.child.as_ref().map(Child::id);
        let watchdog_eligible = has_active_outputs && child_owns_or_no_lock;

        self.tracker.sync_healthy_lock_state(
            lock.phase,
            lock.live,
            lock.secure,
            self.child.is_some(),
            watchdog_eligible,
            lock.now,
        );

        watchdog_eligible
            && self
                .tracker
                .is_running_child_unhealthy(self.child.is_some(), lock.secure, lock.now)
    }

    fn handle_spawn(
        &mut self,
        result: std::io::Result<Child>,
        lock: &LockSnapshot,
        has_active_outputs: bool,
    ) -> LockerPollOutcome {
        match result {
            Ok(child) => {
                let pid = child.id();
                self.child = Some(child);
                let outcome = self.tracker.note_spawned(pid);
                let spawned_child_owns_or_no_lock =
                    lock.client_pid.is_none() || lock.client_pid == Some(pid);
                self.tracker.sync_healthy_lock_state(
                    lock.phase,
                    lock.live,
                    lock.secure,
                    true,
                    has_active_outputs && spawned_child_owns_or_no_lock,
                    lock.now,
                );
                outcome
            }
            Err(err) => {
                warn!(
                    error = %err,
                    phase = lock.phase.as_str(),
                    "failed to spawn kylver-shell --locker; scheduling backoff retry"
                );
                self.tracker.record_failure(lock.now)
            }
        }
    }

    /// Gracefully stops any supervised `kylver-shell --locker` child process (`SIGTERM` via safe
    /// `rustix::process::kill_process`, polling `try_wait()` up to `grace`, escalating to
    /// `SIGKILL` + `wait()`) and suppresses all future spawns.
    pub fn shutdown(&mut self, grace: Duration) {
        self.tracker.mark_shutdown();
        if let Some(mut child) = self.child.take() {
            terminate_child(&mut child, grace);
        }
    }
}

impl Drop for LockerSupervisor {
    fn drop(&mut self) {
        if self.child.is_some() {
            self.shutdown(Duration::from_millis(500));
        }
    }
}

fn spawn_locker_process(
    binary_hint: Option<&Path>,
    extra_args: &[String],
    socket_name: &str,
    extra_env: &[(String, String)],
) -> std::io::Result<Child> {
    let binary = resolve_shell_binary(binary_hint);
    let xcursor_size = crate::cursor_theme::effective_cursor_size().to_string();
    let xcursor_theme = crate::cursor_theme::effective_cursor_theme_name();

    let mut cmd = crate::rlimit::command(&binary);
    cmd.arg("--locker")
        .args(extra_args)
        .stdin(Stdio::null())
        .env("WAYLAND_DISPLAY", socket_name)
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XCURSOR_SIZE", xcursor_size)
        .env("XCURSOR_THEME", xcursor_theme)
        .env_remove("WAYLAND_SOCKET")
        .env_remove("DISPLAY");

    for (key, value) in extra_env {
        if !matches!(
            key.as_str(),
            "WAYLAND_SOCKET" | "WAYLAND_DISPLAY" | "DISPLAY"
        ) {
            cmd.env(key, value);
        }
    }

    let child = cmd.spawn()?;
    info!(
        binary = %binary.display(),
        pid = child.id(),
        wayland_display = socket_name,
        extra_args = ?extra_args,
        "spawned isolated built-in kylver-shell --locker"
    );
    Ok(child)
}

fn terminate_child(child: &mut Child, grace: Duration) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }

    let pid = i32::try_from(child.id()).ok().and_then(Pid::from_raw);
    if let Some(pid) = pid
        && let Err(err) = kill_process(pid, Signal::TERM)
    {
        debug!(
            pid = pid.as_raw_pid(),
            error = %err,
            "failed to send SIGTERM to kylver-shell --locker child"
        );
    }

    if wait_for_exit(child, grace) {
        return;
    }
    warn!(
        pid = child.id(),
        grace_ms = grace.as_millis(),
        "kylver-shell --locker did not exit within grace period; escalating to SIGKILL"
    );
    if let Some(pid) = pid {
        if kill_process(pid, Signal::KILL).is_err() {
            let _ = child.kill();
        }
    } else {
        let _ = child.kill();
    }
    let _ = child.wait();
}

fn wait_for_exit(child: &mut Child, grace: Duration) -> bool {
    let deadline = Instant::now()
        .checked_add(grace)
        .unwrap_or_else(Instant::now);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let remaining = deadline.saturating_duration_since(now);
                std::thread::sleep(remaining.min(SHUTDOWN_POLL_INTERVAL));
            }
            Err(err) => {
                warn!(
                    pid = child.id(),
                    error = %err,
                    "failed to poll kylver-shell --locker child during shutdown"
                );
                break;
            }
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use std::{
        path::PathBuf,
        time::{Duration, Instant},
    };

    use kylver_core::{Action, SessionLockPhase, Size};
    use smithay::reexports::wayland_server::Display;

    use super::{
        LockerDecision, LockerPollOutcome, LockerSupervisor, LockerSupervisorPolicy,
        LockerSupervisorStatus, LockerSupervisorTracker,
    };
    use crate::state::KylverState;

    #[test]
    fn default_backoff_ladder_follows_200ms_500ms_1s_2s_capped_at_3s() {
        let policy = LockerSupervisorPolicy::default();
        for (attempt, millis) in [
            (0, 200),
            (1, 200),
            (2, 500),
            (3, 1000),
            (4, 2000),
            (5, 3000),
            (6, 3000),
            (100, 3000),
        ] {
            assert_eq!(
                policy.backoff_for_attempt(attempt),
                Duration::from_millis(millis)
            );
        }
    }

    #[test]
    fn tracker_spawns_only_for_locking_or_crashed_without_live_client() {
        let tracker = LockerSupervisorTracker::new(LockerSupervisorPolicy::default());
        let now = Instant::now();

        for (phase, live, running) in [
            (SessionLockPhase::Unlocked, false, false),
            (SessionLockPhase::Locked, true, false),
            (SessionLockPhase::Locking, true, false),
            (SessionLockPhase::Locking, false, true),
        ] {
            assert_eq!(
                tracker.evaluate(phase, live, running, now),
                LockerDecision::Idle
            );
        }
        assert_eq!(
            tracker.evaluate(SessionLockPhase::Locking, false, false, now),
            LockerDecision::SpawnNow
        );
        assert_eq!(
            tracker.evaluate(SessionLockPhase::LockedCrashed, false, false, now),
            LockerDecision::SpawnNow
        );
    }

    #[test]
    fn tracker_backoff_progression_and_reset_on_unlock_and_confirmed_lock() {
        let mut tracker = LockerSupervisorTracker::new(LockerSupervisorPolicy::default());
        let now = exercise_backoff_ladder(&mut tracker, Instant::now());
        check_backoff_reset(&mut tracker, now);
    }

    fn exercise_backoff_ladder(tracker: &mut LockerSupervisorTracker, mut now: Instant) -> Instant {
        let expected = [
            Duration::from_millis(200),
            Duration::from_millis(500),
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::from_secs(3),
            Duration::from_secs(3),
        ];

        for (idx, &expected_backoff) in expected.iter().enumerate() {
            let attempt_num = u32::try_from(idx + 1).expect("small test index");
            assert_eq!(
                tracker.evaluate(SessionLockPhase::LockedCrashed, false, false, now),
                LockerDecision::SpawnNow
            );
            assert_eq!(
                tracker.note_spawned(4000 + attempt_num),
                LockerPollOutcome::Spawned {
                    pid: 4000 + attempt_num,
                    spawn_count: attempt_num,
                }
            );
            let failure = tracker.record_failure(now);
            assert_eq!(
                failure,
                LockerPollOutcome::ScheduledRetry {
                    attempt: attempt_num,
                    backoff: expected_backoff,
                }
            );
            assert_eq!(tracker.next_deadline(now), Some(expected_backoff));
            assert_eq!(
                tracker.evaluate(SessionLockPhase::LockedCrashed, false, false, now),
                LockerDecision::WaitBackoff {
                    attempt: attempt_num,
                    remaining: expected_backoff,
                }
            );

            now += expected_backoff;
            assert_eq!(tracker.next_deadline(now), Some(Duration::ZERO));
            assert_eq!(
                tracker.evaluate(SessionLockPhase::LockedCrashed, false, false, now),
                LockerDecision::SpawnNow
            );
        }

        now
    }

    fn check_backoff_reset(tracker: &mut LockerSupervisorTracker, mut now: Instant) {
        // Confirmed lock before surface commit (`is_lock_secure == false`) must NOT reset backoff.
        tracker.sync_healthy_lock_state(SessionLockPhase::Locked, true, false, true, true, now);
        assert_eq!(tracker.consecutive_failures(), 6);

        // Lock-secure for less than `healthy_reset_window` (5 s) must NOT reset backoff yet.
        tracker.sync_healthy_lock_state(SessionLockPhase::Locked, true, true, true, true, now);
        tracker.sync_healthy_lock_state(
            SessionLockPhase::Locked,
            true,
            true,
            true,
            true,
            now + Duration::from_secs(4),
        );
        assert_eq!(tracker.consecutive_failures(), 6);

        // Sustained lock-secure for >= `healthy_reset_window` resets consecutive failures to 0.
        now += tracker.policy().healthy_reset_window;
        tracker.sync_healthy_lock_state(SessionLockPhase::Locked, true, true, true, true, now);
        assert_eq!(tracker.consecutive_failures(), 0);
        // Subsequent crash restarts backoff from attempt 1 (200 ms).
        assert_eq!(
            tracker.record_failure(now),
            LockerPollOutcome::ScheduledRetry {
                attempt: 1,
                backoff: Duration::from_millis(200),
            }
        );

        // Unlock immediately resets backoff and clears BackoffPending.
        tracker.sync_healthy_lock_state(SessionLockPhase::Unlocked, false, false, false, true, now);
        assert_eq!(tracker.consecutive_failures(), 0);
        assert_eq!(tracker.status(), LockerSupervisorStatus::Idle);
        assert_eq!(tracker.next_deadline(now), None);
    }

    #[test]
    fn crash_after_lock_before_surface_commit_escalates_backoff_ladder() {
        let mut tracker = LockerSupervisorTracker::new(LockerSupervisorPolicy::default());
        let mut now = Instant::now();
        let expected = [
            Duration::from_millis(200),
            Duration::from_millis(500),
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::from_secs(3),
            Duration::from_secs(3),
        ];

        for (idx, &expected_backoff) in expected.iter().enumerate() {
            let attempt_num = u32::try_from(idx + 1).expect("small test index");
            let phase = if idx == 0 {
                SessionLockPhase::Locking
            } else {
                SessionLockPhase::LockedCrashed
            };
            assert_eq!(
                tracker.evaluate(phase, false, false, now),
                LockerDecision::SpawnNow
            );
            let _ = tracker.note_spawned(5000 + attempt_num);

            // Locker acquires `ext_session_lock_v1::locked` (`Locked`, live client) but crashes
            // BEFORE committing a lock surface (`is_lock_secure == false`).
            tracker.sync_healthy_lock_state(
                SessionLockPhase::Locked,
                true,
                false,
                true,
                true,
                now + Duration::from_secs(10),
            );
            assert_eq!(
                tracker.consecutive_failures(),
                attempt_num.saturating_sub(1),
                "uncommitted lock must never reset failure counter"
            );

            assert_eq!(
                tracker.record_failure(now),
                LockerPollOutcome::ScheduledRetry {
                    attempt: attempt_num,
                    backoff: expected_backoff,
                }
            );
            now += expected_backoff;
        }
    }

    #[test]
    fn sigkill_before_eof_intermediate_poll_preserves_backoff_pending() {
        let mut tracker = LockerSupervisorTracker::new(LockerSupervisorPolicy::default());
        let t0 = Instant::now();

        let _ = tracker.note_spawned(7777);
        // Locker had been lock-secure for a full minute before being SIGKILLed.
        tracker.sync_healthy_lock_state(SessionLockPhase::Locked, true, true, true, true, t0);
        let t_kill = t0 + Duration::from_secs(60);
        tracker.sync_healthy_lock_state(SessionLockPhase::Locked, true, true, true, true, t_kill);

        // Child exits via SIGKILL before Wayland EOF is dispatched -> record_failure clears
        // `secure_since` and enters 200 ms BackoffPending.
        assert_eq!(
            tracker.record_failure(t_kill),
            LockerPollOutcome::ScheduledRetry {
                attempt: 1,
                backoff: Duration::from_millis(200),
            }
        );

        // Intermediate poll 10 ms later while Wayland EOF is still in flight (phase still Locked,
        // live client still appears present, no running child) must preserve BackoffPending!
        let t_mid = t_kill + Duration::from_millis(10);
        tracker.sync_healthy_lock_state(SessionLockPhase::Locked, true, true, false, true, t_mid);
        assert_eq!(tracker.consecutive_failures(), 1);
        assert_eq!(
            tracker.status(),
            LockerSupervisorStatus::BackoffPending {
                attempt: 1,
                restart_at: t_kill + Duration::from_millis(200),
            }
        );

        // Once EOF arrives (`LockedCrashed`), evaluator enforces remaining 190 ms backoff.
        assert_eq!(
            tracker.evaluate(SessionLockPhase::LockedCrashed, false, false, t_mid),
            LockerDecision::WaitBackoff {
                attempt: 1,
                remaining: Duration::from_millis(190),
            }
        );
    }

    #[test]
    fn third_party_locker_handoff_treats_built_in_exit_as_clean() {
        // Another locker PID holds the confirmed lock -> exited built-in locker is clean.
        assert!(
            !LockerSupervisorTracker::should_treat_child_exit_as_failure(
                SessionLockPhase::Locked,
                true,
                1234,
                false,
                Some(9999),
            )
        );
        // Same PID as the active lock client exited non-zero (SIGKILL-before-EOF) -> failure.
        assert!(LockerSupervisorTracker::should_treat_child_exit_as_failure(
            SessionLockPhase::Locked,
            true,
            1234,
            false,
            Some(1234),
        ));
        // Unknown active PID with non-zero exit while locked -> fail-safe failure.
        assert!(LockerSupervisorTracker::should_treat_child_exit_as_failure(
            SessionLockPhase::Locked,
            true,
            1234,
            false,
            None,
        ));
        // Clean unlock exit -> clean.
        let unlock_failure = LockerSupervisorTracker::should_treat_child_exit_as_failure(
            SessionLockPhase::Unlocked,
            false,
            1234,
            true,
            None,
        );
        assert!(!unlock_failure);
    }

    #[test]
    fn tracker_shutdown_suppresses_all_future_spawns() {
        let mut tracker = LockerSupervisorTracker::new(LockerSupervisorPolicy::default());
        let now = Instant::now();
        tracker.mark_shutdown();
        assert_eq!(tracker.status(), LockerSupervisorStatus::ShuttingDown);
        assert_eq!(tracker.status().as_str(), "shutting-down");
        for phase in [SessionLockPhase::Locking, SessionLockPhase::LockedCrashed] {
            assert_eq!(
                tracker.evaluate(phase, false, false, now),
                LockerDecision::Idle
            );
        }
        assert_eq!(tracker.record_failure(now), LockerPollOutcome::Unchanged);
        assert_eq!(tracker.next_deadline(now), None);
    }

    #[test]
    fn supervisor_schedules_backoff_on_missing_binary_and_resets_when_unlocked() {
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "wayland-locker-supervisor-test".to_owned(),
            Size::new(1280, 720),
            true,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        let mut supervisor = LockerSupervisor::with_defaults(Some(PathBuf::from(
            "/nonexistent/kylver-shell-locker-binary",
        )));
        let t0 = Instant::now();

        // While unlocked, poll is a no-op.
        assert_eq!(
            supervisor.poll(&mut state, "wayland-locker-supervisor-test", &[], t0),
            LockerPollOutcome::Unchanged
        );
        assert_eq!(supervisor.status(), LockerSupervisorStatus::Idle);
        assert_eq!(supervisor.next_deadline(t0), None);

        // Request lock -> spawn fails -> 200 ms backoff scheduled.
        state.dispatch(Action::LockSession);
        assert_eq!(
            supervisor.poll(&mut state, "wayland-locker-supervisor-test", &[], t0),
            LockerPollOutcome::ScheduledRetry {
                attempt: 1,
                backoff: Duration::from_millis(200),
            }
        );
        assert_eq!(supervisor.status().as_str(), "backoff");
        assert_eq!(
            supervisor.next_deadline(t0),
            Some(Duration::from_millis(200))
        );

        // Polling before deadline does not retry prematurely.
        let early = supervisor.poll(
            &mut state,
            "wayland-locker-supervisor-test",
            &[],
            t0 + Duration::from_millis(100),
        );
        assert_eq!(early, LockerPollOutcome::Unchanged);

        // Polling at deadline retries and advances to 500 ms.
        let t1 = t0 + Duration::from_millis(200);
        assert_eq!(
            supervisor.poll(&mut state, "wayland-locker-supervisor-test", &[], t1),
            LockerPollOutcome::ScheduledRetry {
                attempt: 2,
                backoff: Duration::from_millis(500),
            }
        );

        // Unlock resets backoff cleanly.
        state.dispatch(Action::SessionUnlocked);
        assert_eq!(
            supervisor.poll(&mut state, "wayland-locker-supervisor-test", &[], t1),
            LockerPollOutcome::Unchanged
        );
        assert_eq!(supervisor.status(), LockerSupervisorStatus::Idle);
        assert_eq!(supervisor.next_deadline(t1), None);

        supervisor.shutdown(Duration::from_millis(50));
        assert_eq!(supervisor.status(), LockerSupervisorStatus::ShuttingDown);
    }

    #[test]
    fn supervisor_reaps_short_lived_child_and_shuts_down_running_child_cleanly() {
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "wayland-locker-reap-test".to_owned(),
            Size::new(1280, 720),
            true,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        // `/bin/false` ignores `--locker` and exits immediately with status 1.
        if std::path::Path::new("/bin/false").is_file() {
            let mut supervisor = LockerSupervisor::with_defaults(Some(PathBuf::from("/bin/false")));
            state.dispatch(Action::LockSession);
            let t0 = Instant::now();
            let spawned = supervisor.poll(&mut state, "wayland-locker-reap-test", &[], t0);
            assert!(matches!(spawned, LockerPollOutcome::Spawned { .. }));
            assert!(supervisor.child_pid().is_some());

            // Wait briefly for `/bin/false` to exit, then poll to reap and enter backoff.
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut saw_retry = false;
            while Instant::now() < deadline {
                let outcome =
                    supervisor.poll(&mut state, "wayland-locker-reap-test", &[], Instant::now());
                if let LockerPollOutcome::ScheduledRetry { attempt, backoff } = outcome {
                    assert_eq!(attempt, 1);
                    assert_eq!(backoff, Duration::from_millis(200));
                    saw_retry = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(
                saw_retry,
                "supervisor must reap exited locker child and schedule 200ms backoff"
            );
            assert!(supervisor.child_pid().is_none());
            supervisor.shutdown(Duration::from_millis(50));
        }
    }

    #[test]
    fn tracker_flags_unhealthy_child_when_never_becoming_lock_secure() {
        let policy = LockerSupervisorPolicy {
            unhealthy_commit_timeout: Duration::from_secs(10),
            ..LockerSupervisorPolicy::default()
        };
        let mut tracker = LockerSupervisorTracker::new(policy);
        let t0 = Instant::now();

        let _ = tracker.note_spawned(8888);
        tracker.sync_healthy_lock_state(SessionLockPhase::Locked, true, false, true, true, t0);
        assert!(!tracker.is_running_child_unhealthy(true, false, t0));
        assert_eq!(tracker.next_deadline(t0), Some(Duration::from_secs(10)));

        let t_mid = t0 + Duration::from_secs(9);
        tracker.sync_healthy_lock_state(SessionLockPhase::Locked, true, false, true, true, t_mid);
        assert!(!tracker.is_running_child_unhealthy(true, false, t_mid));
        assert_eq!(tracker.next_deadline(t_mid), Some(Duration::from_secs(1)));

        let t_expired = t0 + Duration::from_secs(10);
        tracker.sync_healthy_lock_state(
            SessionLockPhase::Locked,
            true,
            false,
            true,
            true,
            t_expired,
        );
        assert!(tracker.is_running_child_unhealthy(true, false, t_expired));
        assert_eq!(tracker.next_deadline(t_expired), Some(Duration::ZERO));

        // Once lock becomes secure, unhealthy watchdog resets cleanly and produces no wakeups.
        tracker.sync_healthy_lock_state(
            SessionLockPhase::Locked,
            true,
            true,
            true,
            true,
            t_expired,
        );
        assert!(!tracker.is_running_child_unhealthy(true, true, t_expired));
        assert_eq!(tracker.next_deadline(t_expired), None);
    }

    #[test]
    fn watchdog_disarms_on_zero_outputs_hot_unplug_and_external_lock_owner() {
        let policy = LockerSupervisorPolicy {
            unhealthy_commit_timeout: Duration::from_secs(10),
            ..LockerSupervisorPolicy::default()
        };
        let mut tracker = LockerSupervisorTracker::new(policy);
        let t0 = Instant::now();

        let _ = tracker.note_spawned(9999);
        // Simulate hot-unplug (0 active independent outputs => `watchdog_eligible = false`).
        tracker.sync_healthy_lock_state(SessionLockPhase::Locked, true, false, true, false, t0);
        assert_eq!(
            tracker.next_deadline(t0),
            None,
            "zero-output locked state must never schedule a busy-loop watchdog deadline"
        );
        assert!(!tracker.is_running_child_unhealthy(true, false, t0));

        // Even well past the 10 s timeout with 0 active outputs, deadline stays None (no 100% CPU
        // Duration::ZERO spin!) and child is not flagged unhealthy.
        let t_unplugged = t0 + Duration::from_secs(30);
        tracker.sync_healthy_lock_state(
            SessionLockPhase::Locked,
            true,
            false,
            true,
            false,
            t_unplugged,
        );
        assert_eq!(tracker.next_deadline(t_unplugged), None);
        assert!(!tracker.is_running_child_unhealthy(true, false, t_unplugged));

        // When a monitor is hot-plugged back in (`watchdog_eligible = true`), the locker gets a
        // fresh full 10 s commit window instead of being killed immediately.
        tracker.sync_healthy_lock_state(
            SessionLockPhase::Locked,
            true,
            false,
            true,
            true,
            t_unplugged,
        );
        assert!(!tracker.is_running_child_unhealthy(true, false, t_unplugged));
        assert_eq!(
            tracker.next_deadline(t_unplugged),
            Some(Duration::from_secs(10))
        );

        // If an external lock client owns the lock (`watchdog_eligible = false`), any previously
        // armed timer clears immediately and produces no wakeups.
        let t_handoff = t_unplugged + Duration::from_secs(5);
        tracker.sync_healthy_lock_state(
            SessionLockPhase::Locked,
            true,
            false,
            true,
            false,
            t_handoff,
        );
        assert_eq!(tracker.next_deadline(t_handoff), None);
        assert!(!tracker.is_running_child_unhealthy(true, false, t_handoff));
    }

    #[test]
    fn supervisor_terminates_wedged_child_that_never_commits_lock_surface() {
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "wayland-locker-unhealthy-test".to_owned(),
            Size::new(1280, 720),
            true,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        // `/bin/sleep` (or `/usr/bin/sleep`) stays alive without ever connecting or committing.
        let sleep_bin = ["/bin/sleep", "/usr/bin/sleep"]
            .into_iter()
            .map(PathBuf::from)
            .find(|p| p.is_file());
        if let Some(sleep_bin) = sleep_bin {
            let policy = LockerSupervisorPolicy {
                unhealthy_commit_timeout: Duration::from_millis(100),
                ..LockerSupervisorPolicy::default()
            };
            // Note: `sleep` rejects `--locker`, so use `/bin/sh -c "sleep 30"` via a wrapper script
            // in a temp dir so the child stays alive until terminated.
            let tmp = tempfile::tempdir().expect("tempdir");
            let hung_locker = tmp.path().join("hung-locker.sh");
            std::fs::write(
                &hung_locker,
                format!("#!/bin/sh\nexec {} 30\n", sleep_bin.display()),
            )
            .expect("write hung locker script");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&hung_locker, std::fs::Permissions::from_mode(0o755))
                    .expect("chmod hung locker script");
            }

            let mut supervisor = LockerSupervisor::new(Some(hung_locker), policy);
            state.dispatch(Action::LockSession);
            let t0 = Instant::now();
            let spawned = supervisor.poll(&mut state, "wayland-locker-unhealthy-test", &[], t0);
            assert!(matches!(spawned, LockerPollOutcome::Spawned { .. }));
            assert!(supervisor.child_pid().is_some());

            // Before timeout: child stays running.
            let before_timeout = supervisor.poll(
                &mut state,
                "wayland-locker-unhealthy-test",
                &[],
                t0 + Duration::from_millis(50),
            );
            assert_eq!(before_timeout, LockerPollOutcome::Unchanged);
            assert!(supervisor.child_pid().is_some());

            // At timeout with `is_session_lock_secure() == false`: supervisor terminates wedged
            // child and schedules 200 ms backoff respawn.
            let outcome = supervisor.poll(
                &mut state,
                "wayland-locker-unhealthy-test",
                &[],
                t0 + Duration::from_millis(120),
            );
            assert_eq!(
                outcome,
                LockerPollOutcome::ScheduledRetry {
                    attempt: 1,
                    backoff: Duration::from_millis(200),
                }
            );
            assert!(supervisor.child_pid().is_none());
            supervisor.shutdown(Duration::from_millis(50));
        }
    }
}
