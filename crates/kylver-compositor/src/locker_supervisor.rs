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
    process::{Child, Command},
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

/// Pure backoff and respawn timing policy governing [`LockerSupervisor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockerSupervisorPolicy {
    /// Ordered bounded backoff schedule indexed by 1-based failure attempt (attempts past the end
    /// clamp to the final entry).
    pub backoff_schedule: [Duration; 5],
}

impl Default for LockerSupervisorPolicy {
    fn default() -> Self {
        Self {
            backoff_schedule: DEFAULT_LOCKER_BACKOFF_SCHEDULE,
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

    /// Resets exponential backoff state once the session unlocks or a locker confirms
    /// [`SessionLockPhase::Locked`] with a live `ext_session_lock_v1` client.
    pub fn sync_healthy_lock_state(
        &mut self,
        phase: SessionLockPhase,
        has_live_lock_client: bool,
        has_running_child: bool,
    ) {
        if self.shutting_down {
            return;
        }
        let reset_backoff = phase == SessionLockPhase::Unlocked
            || (phase == SessionLockPhase::Locked && has_live_lock_client);
        if reset_backoff {
            self.consecutive_failures = 0;
            if !has_running_child {
                self.status = LockerSupervisorStatus::Idle;
            }
        }
    }

    /// Records a successfully spawned locker child process.
    pub fn note_spawned(&mut self, pid: u32) -> LockerPollOutcome {
        self.spawn_count = self.spawn_count.saturating_add(1);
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
            return LockerPollOutcome::ReapedClean;
        }
        self.consecutive_failures = 0;
        self.status = LockerSupervisorStatus::Idle;
        LockerPollOutcome::ReapedClean
    }

    /// Records that a locker child exited or failed to spawn while a locker is still required,
    /// scheduling the next bounded backoff retry.
    pub fn record_failure(&mut self, now: Instant) -> LockerPollOutcome {
        if self.shutting_down {
            self.status = LockerSupervisorStatus::ShuttingDown;
            return LockerPollOutcome::Unchanged;
        }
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
        if self.shutting_down
            || has_running_child
            || !Self::needs_locker(phase, has_live_lock_client)
        {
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

    /// Returns the remaining duration until a pending backoff retry expires, if any.
    #[must_use]
    pub fn next_deadline(&self, now: Instant) -> Option<Duration> {
        match self.status {
            LockerSupervisorStatus::BackoffPending { restart_at, .. } => {
                Some(restart_at.saturating_duration_since(now))
            }
            LockerSupervisorStatus::Idle
            | LockerSupervisorStatus::Running { .. }
            | LockerSupervisorStatus::ShuttingDown => None,
        }
    }

    /// Marks the tracker as shutting down, suppressing all future spawns.
    pub fn mark_shutdown(&mut self) {
        self.shutting_down = true;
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
        let _ = state.poll_session_lock();
        let phase = state.core.session_lock_phase();
        let has_live_lock_client = state.session_lock.active_client_id().is_some();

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

        if let Some((pid, exit_status)) = child_exited {
            let treat_as_failure =
                LockerSupervisorTracker::needs_locker(phase, has_live_lock_client)
                    || (phase != SessionLockPhase::Unlocked && !exit_status.success());
            if treat_as_failure {
                warn!(
                    pid,
                    status = %exit_status,
                    phase = phase.as_str(),
                    "kylver-shell --locker exited while session remains locked; scheduling backoff respawn"
                );
                let outcome = self.tracker.record_failure(now);
                state.needs_redraw = true;
                return outcome;
            }
            debug!(
                pid,
                status = %exit_status,
                phase = phase.as_str(),
                "reaped exited kylver-shell --locker child"
            );
            return self.tracker.note_clean_exit();
        }

        self.tracker
            .sync_healthy_lock_state(phase, has_live_lock_client, self.child.is_some());

        match self
            .tracker
            .evaluate(phase, has_live_lock_client, self.child.is_some(), now)
        {
            LockerDecision::Idle | LockerDecision::WaitBackoff { .. } => {
                LockerPollOutcome::Unchanged
            }
            LockerDecision::SpawnNow => {
                match spawn_locker_process(
                    self.binary_hint.as_deref(),
                    &self.extra_args,
                    socket_name,
                    extra_env,
                ) {
                    Ok(child) => {
                        let pid = child.id();
                        self.child = Some(child);
                        let outcome = self.tracker.note_spawned(pid);
                        state.needs_redraw = true;
                        outcome
                    }
                    Err(err) => {
                        warn!(
                            error = %err,
                            phase = phase.as_str(),
                            "failed to spawn kylver-shell --locker; scheduling backoff retry"
                        );
                        let outcome = self.tracker.record_failure(now);
                        state.needs_redraw = true;
                        outcome
                    }
                }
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

    let mut cmd = Command::new(&binary);
    cmd.arg("--locker")
        .args(extra_args)
        .env("WAYLAND_DISPLAY", socket_name)
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XCURSOR_SIZE", xcursor_size)
        .env("XCURSOR_THEME", xcursor_theme)
        .env_remove("WAYLAND_SOCKET")
        .env_remove("DISPLAY");

    for (key, value) in extra_env {
        if key != "WAYLAND_SOCKET" && key != "WAYLAND_DISPLAY" && key != "DISPLAY" {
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

    let deadline = Instant::now()
        .checked_add(grace)
        .unwrap_or_else(Instant::now);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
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
        assert_eq!(policy.backoff_for_attempt(0), Duration::from_millis(200));
        assert_eq!(policy.backoff_for_attempt(1), Duration::from_millis(200));
        assert_eq!(policy.backoff_for_attempt(2), Duration::from_millis(500));
        assert_eq!(policy.backoff_for_attempt(3), Duration::from_secs(1));
        assert_eq!(policy.backoff_for_attempt(4), Duration::from_secs(2));
        assert_eq!(policy.backoff_for_attempt(5), Duration::from_secs(3));
        assert_eq!(policy.backoff_for_attempt(6), Duration::from_secs(3));
        assert_eq!(policy.backoff_for_attempt(100), Duration::from_secs(3));
    }

    #[test]
    fn tracker_spawns_only_for_locking_or_crashed_without_live_client() {
        let tracker = LockerSupervisorTracker::new(LockerSupervisorPolicy::default());
        let now = Instant::now();

        assert_eq!(
            tracker.evaluate(SessionLockPhase::Unlocked, false, false, now),
            LockerDecision::Idle
        );
        assert_eq!(
            tracker.evaluate(SessionLockPhase::Locked, true, false, now),
            LockerDecision::Idle
        );
        assert_eq!(
            tracker.evaluate(SessionLockPhase::Locking, true, false, now),
            LockerDecision::Idle
        );
        assert_eq!(
            tracker.evaluate(SessionLockPhase::Locking, false, true, now),
            LockerDecision::Idle
        );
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
            assert_eq!(
                tracker.record_failure(now),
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

        // Confirmed lock with a live client resets consecutive failure streak back to 0.
        tracker.sync_healthy_lock_state(SessionLockPhase::Locked, true, true);
        assert_eq!(tracker.consecutive_failures(), 0);
        // Subsequent crash restarts backoff from attempt 1 (200 ms).
        assert_eq!(
            tracker.record_failure(now),
            LockerPollOutcome::ScheduledRetry {
                attempt: 1,
                backoff: Duration::from_millis(200),
            }
        );

        // Unlock also resets backoff and clears BackoffPending.
        tracker.sync_healthy_lock_state(SessionLockPhase::Unlocked, false, false);
        assert_eq!(tracker.consecutive_failures(), 0);
        assert_eq!(tracker.status(), LockerSupervisorStatus::Idle);
        assert_eq!(tracker.next_deadline(now), None);
    }

    #[test]
    fn tracker_shutdown_suppresses_all_future_spawns() {
        let mut tracker = LockerSupervisorTracker::new(LockerSupervisorPolicy::default());
        let now = Instant::now();
        tracker.mark_shutdown();
        assert_eq!(tracker.status(), LockerSupervisorStatus::ShuttingDown);
        assert_eq!(tracker.status().as_str(), "shutting-down");
        assert_eq!(
            tracker.evaluate(SessionLockPhase::Locking, false, false, now),
            LockerDecision::Idle
        );
        assert_eq!(
            tracker.evaluate(SessionLockPhase::LockedCrashed, false, false, now),
            LockerDecision::Idle
        );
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
        assert_eq!(
            supervisor.poll(
                &mut state,
                "wayland-locker-supervisor-test",
                &[],
                t0 + Duration::from_millis(100),
            ),
            LockerPollOutcome::Unchanged
        );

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
}
