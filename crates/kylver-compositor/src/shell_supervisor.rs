// SPDX-License-Identifier: MIT

//! Shell ownership policy and crash-loop supervisor for out-of-process `kylver-shell`.
//!
//! Supports three explicit ownership modes ([`ShellOwnershipMode`]):
//! - [`ShellOwnershipMode::CompositorOwned`]: the compositor spawns `kylver-shell` over a private
//!   pre-authenticated `WAYLAND_SOCKET` pair and restarts unexpected exits with bounded exponential
//!   backoff and a sliding-window crash-loop circuit breaker.
//! - [`ShellOwnershipMode::ExternalSystemd`]: `systemd --user` owns `kylver-shell.service`; the
//!   compositor never spawns a shell child and authenticates incoming connections on
//!   `WAYLAND_DISPLAY` via `SO_PEERCRED` + `/proc/<pid>/exe`.
//! - [`ShellOwnershipMode::Disabled`]: out-of-process `kylver-shell` is disabled (`--no-shell`).

use std::{
    collections::VecDeque,
    path::PathBuf,
    process::Child,
    time::{Duration, Instant},
};

use rustix::process::{Pid, Signal, kill_process};
use smithay::reexports::wayland_server::DisplayHandle;
use tracing::{debug, info, warn};

use crate::shell_protocol::spawn_trusted_shell_with_args;

/// Default grace period given to a running `kylver-shell` child on `force_restart` before
/// escalating from `SIGTERM` to `SIGKILL`.
const FORCE_RESTART_STOP_GRACE: Duration = Duration::from_secs(2);

/// Polling interval while waiting for a `SIGTERM`'d `kylver-shell` child to exit.
const SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_millis(10);

/// Ownership and trust policy for the out-of-process `kylver-shell` daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShellOwnershipMode {
    /// The compositor spawns `kylver-shell` over a pre-authenticated `WAYLAND_SOCKET` pair and
    /// supervises crash recovery with bounded exponential backoff.
    #[default]
    CompositorOwned,
    /// `systemd --user` owns `kylver-shell.service`; the compositor never spawns a shell child and
    /// authenticates connecting clients on `WAYLAND_DISPLAY` via `SO_PEERCRED` + `/proc/<pid>/exe`.
    ExternalSystemd,
    /// Out-of-process `kylver-shell` is disabled (`--no-shell`); the compositor neither spawns nor
    /// trusts external shell connections.
    Disabled,
}

impl ShellOwnershipMode {
    /// Returns the canonical wire string used in [`kylver_protocol::ipc::CompositorSnapshot`].
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CompositorOwned => "compositor-owned",
            Self::ExternalSystemd => "external-systemd",
            Self::Disabled => "disabled",
        }
    }
}

/// Timing and crash-loop thresholds governing [`ShellSupervisor`] restart behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SupervisorPolicy {
    /// Backoff delay before the first restart attempt (`250ms` by default).
    pub initial_backoff: Duration,
    /// Upper bound on exponential restart backoff (`4s` by default).
    pub max_backoff: Duration,
    /// Minimum continuous uptime after which the exponential backoff streak resets (`30s` by
    /// default).
    pub healthy_reset_window: Duration,
    /// Sliding window used to count recent crashes for circuit-breaker tripping (`60s` by default).
    pub crash_window: Duration,
    /// Maximum crashes allowed within [`Self::crash_window`] before opening the circuit breaker
    /// (`5` by default). Set to `0` to disable circuit-breaker tripping.
    pub max_crashes_in_window: usize,
}

impl Default for SupervisorPolicy {
    fn default() -> Self {
        Self {
            initial_backoff: Duration::from_millis(250),
            max_backoff: Duration::from_secs(4),
            healthy_reset_window: Duration::from_secs(30),
            crash_window: Duration::from_secs(60),
            max_crashes_in_window: 5,
        }
    }
}

impl SupervisorPolicy {
    /// Computes the bounded exponential backoff delay for 1-based restart `attempt`.
    ///
    /// With default settings this produces `250ms`, `500ms`, `1s`, `2s`, `4s`, `4s`, ...
    #[must_use]
    pub fn backoff_for_attempt(&self, attempt: u32) -> Duration {
        let shift = attempt.saturating_sub(1).min(30);
        let factor = 1_u32.checked_shl(shift).unwrap_or(u32::MAX);
        self.initial_backoff
            .saturating_mul(factor)
            .min(self.max_backoff)
    }
}

/// Live supervision state of the out-of-process `kylver-shell` daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupervisorStatus {
    /// Shell supervision is disabled ([`ShellOwnershipMode::Disabled`]).
    Disabled,
    /// Shell lifecycle is owned externally by `systemd --user`
    /// ([`ShellOwnershipMode::ExternalSystemd`]).
    External,
    /// Compositor-owned shell has not been started yet or has been shut down.
    Idle,
    /// Compositor-owned `kylver-shell` child process is currently running.
    Running {
        /// OS process ID of the running `kylver-shell` child.
        pid: u32,
    },
    /// Previous `kylver-shell` child exited; waiting until `restart_at` to spawn a replacement.
    BackoffPending {
        /// 1-based restart attempt counter for the current crash streak.
        attempt: u32,
        /// Monotonic timestamp when the next spawn attempt becomes due.
        restart_at: Instant,
    },
    /// Crash-loop circuit breaker tripped; automatic respawns are paused until manual recovery
    /// (`kylverctl shell restart`).
    CircuitOpen {
        /// Number of crashes recorded within the configured sliding crash window.
        crashes_in_window: usize,
    },
}

impl SupervisorStatus {
    /// Returns the canonical wire string used in [`kylver_protocol::ipc::CompositorSnapshot`].
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::External => "external",
            Self::Idle => "idle",
            Self::Running { .. } => "running",
            Self::BackoffPending { .. } => "backoff",
            Self::CircuitOpen { .. } => "circuit-open",
        }
    }
}

/// State transition reported by [`ShellSupervisor::poll`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupervisorPollOutcome {
    /// No supervision state change occurred on this poll tick.
    Unchanged,
    /// Running shell exited (or a respawn failed) and a backoff timer was scheduled.
    ScheduledRestart {
        /// 1-based restart attempt number for the current crash streak.
        attempt: u32,
        /// Backoff delay before spawning the replacement.
        backoff: Duration,
    },
    /// Replacement `kylver-shell` child process was spawned successfully.
    Respawned {
        /// OS process ID of the newly spawned child.
        pid: u32,
        /// Cumulative number of compositor-initiated restarts in this session.
        restart_count: u32,
    },
    /// Crash-loop circuit breaker tripped; automatic respawns are paused until
    /// [`ShellSupervisor::force_restart`].
    CircuitOpened {
        /// Number of crashes recorded within the sliding crash window.
        crashes_in_window: usize,
    },
}

/// Pure clock-injected supervision state tracker backing [`ShellSupervisor`].
#[derive(Debug, Clone)]
struct SupervisorTracker {
    mode: ShellOwnershipMode,
    policy: SupervisorPolicy,
    status: SupervisorStatus,
    started_at: Option<Instant>,
    consecutive_failures: u32,
    recent_crashes: VecDeque<Instant>,
    restart_count: u32,
    shutting_down: bool,
}

impl SupervisorTracker {
    fn supervises_child(&self) -> bool {
        self.mode == ShellOwnershipMode::CompositorOwned && !self.shutting_down
    }

    fn new(mode: ShellOwnershipMode, policy: SupervisorPolicy) -> Self {
        let status = initial_status_for_mode(mode);
        Self {
            mode,
            policy,
            status,
            started_at: None,
            consecutive_failures: 0,
            recent_crashes: VecDeque::new(),
            restart_count: 0,
            shutting_down: false,
        }
    }

    fn note_running(&mut self, pid: u32, now: Instant, is_restart: bool) {
        self.started_at = Some(now);
        if is_restart {
            self.restart_count = self.restart_count.saturating_add(1);
        }
        self.status = SupervisorStatus::Running { pid };
    }

    fn note_still_alive(&mut self, now: Instant) {
        if let Some(started) = self.started_at
            && now.saturating_duration_since(started) >= self.policy.healthy_reset_window
        {
            self.consecutive_failures = 0;
        }
    }

    fn record_failure(&mut self, now: Instant) -> SupervisorPollOutcome {
        if let Some(started) = self.started_at.take()
            && now.saturating_duration_since(started) >= self.policy.healthy_reset_window
        {
            self.consecutive_failures = 0;
        }

        while let Some(&oldest) = self.recent_crashes.front() {
            if now.saturating_duration_since(oldest) >= self.policy.crash_window {
                let _ = self.recent_crashes.pop_front();
            } else {
                break;
            }
        }
        self.recent_crashes.push_back(now);

        let crashes_in_window = self.recent_crashes.len();
        if self.policy.max_crashes_in_window > 0
            && crashes_in_window >= self.policy.max_crashes_in_window
        {
            self.status = SupervisorStatus::CircuitOpen { crashes_in_window };
            warn!(
                crashes_in_window,
                window_secs = self.policy.crash_window.as_secs(),
                "kylver-shell crash-loop circuit breaker opened; run `kylverctl shell restart` to recover"
            );
            return SupervisorPollOutcome::CircuitOpened { crashes_in_window };
        }

        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        let attempt = self.consecutive_failures;
        let backoff = self.policy.backoff_for_attempt(attempt);
        let restart_at = now.checked_add(backoff).unwrap_or(now);
        self.status = SupervisorStatus::BackoffPending {
            attempt,
            restart_at,
        };
        info!(
            attempt,
            backoff_ms = backoff.as_millis(),
            crashes_in_window,
            "scheduled supervised kylver-shell restart"
        );
        SupervisorPollOutcome::ScheduledRestart { attempt, backoff }
    }

    fn is_respawn_due(&self, now: Instant) -> bool {
        matches!(
            self.status,
            SupervisorStatus::BackoffPending { restart_at, .. } if now >= restart_at
        )
    }

    fn next_wakeup(&self, now: Instant) -> Option<Duration> {
        match self.status {
            SupervisorStatus::BackoffPending { restart_at, .. } => {
                Some(restart_at.saturating_duration_since(now))
            }
            _ => None,
        }
    }

    fn reset_for_manual_restart(&mut self) {
        self.started_at = None;
        self.consecutive_failures = 0;
        self.recent_crashes.clear();
        self.status = initial_status_for_mode(self.mode);
    }

    fn mark_shutdown(&mut self) {
        self.shutting_down = true;
        self.started_at = None;
        self.status = initial_status_for_mode(self.mode);
    }
}

const fn initial_status_for_mode(mode: ShellOwnershipMode) -> SupervisorStatus {
    match mode {
        ShellOwnershipMode::Disabled => SupervisorStatus::Disabled,
        ShellOwnershipMode::ExternalSystemd => SupervisorStatus::External,
        ShellOwnershipMode::CompositorOwned => SupervisorStatus::Idle,
    }
}

/// Supervises the lifecycle of a compositor-owned `kylver-shell` child process with bounded
/// exponential backoff, healthy-uptime reset, crash-loop circuit breaker, and graceful shutdown.
pub struct ShellSupervisor {
    tracker: SupervisorTracker,
    binary_hint: Option<PathBuf>,
    child: Option<Child>,
}

impl ShellSupervisor {
    /// Creates a new supervisor for `mode`, optional explicit shell binary path, and `policy`.
    #[must_use]
    pub fn new(
        mode: ShellOwnershipMode,
        binary_hint: Option<PathBuf>,
        policy: SupervisorPolicy,
    ) -> Self {
        Self {
            tracker: SupervisorTracker::new(mode, policy),
            binary_hint,
            child: None,
        }
    }

    /// Creates a new supervisor using [`SupervisorPolicy::default`].
    #[must_use]
    pub fn with_defaults(mode: ShellOwnershipMode, binary_hint: Option<PathBuf>) -> Self {
        Self::new(mode, binary_hint, SupervisorPolicy::default())
    }

    /// Returns the configured [`ShellOwnershipMode`].
    #[must_use]
    pub const fn mode(&self) -> ShellOwnershipMode {
        self.tracker.mode
    }

    /// Returns the configured [`SupervisorPolicy`].
    #[must_use]
    pub const fn policy(&self) -> SupervisorPolicy {
        self.tracker.policy
    }

    /// Returns the live [`SupervisorStatus`].
    #[must_use]
    pub const fn status(&self) -> SupervisorStatus {
        self.tracker.status
    }

    /// Returns the cumulative number of compositor-initiated `kylver-shell` restarts in this
    /// session.
    #[must_use]
    pub const fn restart_count(&self) -> u32 {
        self.tracker.restart_count
    }

    /// Performs the initial launch of `kylver-shell` in [`ShellOwnershipMode::CompositorOwned`]
    /// mode.
    ///
    /// Does nothing in [`ShellOwnershipMode::ExternalSystemd`] or [`ShellOwnershipMode::Disabled`]
    /// modes, when a child is already running, or after [`Self::shutdown`].
    pub fn start_initial(
        &mut self,
        display: &DisplayHandle,
        socket_name: &str,
        extra_env: &[(String, String)],
        now: Instant,
    ) {
        if !self.tracker.supervises_child() || self.tracker.status != SupervisorStatus::Idle {
            return;
        }
        if self.child.is_some() {
            return;
        }

        match spawn_trusted_shell_with_args(
            display,
            self.binary_hint.as_deref(),
            &[],
            socket_name,
            extra_env,
        ) {
            Ok((_client, child)) => {
                let pid = child.id();
                self.child = Some(child);
                self.tracker.note_running(pid, now, false);
            }
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to spawn initial trusted kylver-shell; scheduling supervised retry"
                );
                let _ = self.tracker.record_failure(now);
            }
        }
    }

    /// Polls the supervised child process via non-blocking `try_wait()` and advances backoff timers
    /// at monotonic time `now`.
    pub fn poll(
        &mut self,
        display: &DisplayHandle,
        socket_name: &str,
        extra_env: &[(String, String)],
        now: Instant,
    ) -> SupervisorPollOutcome {
        if !self.tracker.supervises_child() {
            return SupervisorPollOutcome::Unchanged;
        }

        if let Some(child) = self.child.as_mut() {
            match child.try_wait() {
                Ok(Some(exit_status)) => {
                    let pid = child.id();
                    self.child = None;
                    warn!(
                        pid,
                        status = %exit_status,
                        "trusted kylver-shell exited unexpectedly"
                    );
                    return self.tracker.record_failure(now);
                }
                Ok(None) => {
                    self.tracker.note_still_alive(now);
                    return SupervisorPollOutcome::Unchanged;
                }
                Err(err) => {
                    let pid = child.id();
                    warn!(pid, error = %err, "failed to poll kylver-shell child status");
                    return SupervisorPollOutcome::Unchanged;
                }
            }
        }

        if !self.tracker.is_respawn_due(now) {
            return SupervisorPollOutcome::Unchanged;
        }
        match spawn_trusted_shell_with_args(
            display,
            self.binary_hint.as_deref(),
            &[],
            socket_name,
            extra_env,
        ) {
            Ok((_client, child)) => {
                let pid = child.id();
                self.child = Some(child);
                self.tracker.note_running(pid, now, true);
                SupervisorPollOutcome::Respawned {
                    pid,
                    restart_count: self.tracker.restart_count,
                }
            }
            Err(err) => {
                warn!(error = %err, "failed to respawn trusted kylver-shell");
                self.tracker.record_failure(now)
            }
        }
    }

    /// Returns the remaining duration until a pending backoff restart timer expires, if any.
    ///
    /// Event loops (`drm.rs`, `headless.rs`) fold this into their `calloop` poll timeout so
    /// backoff timers fire promptly without busy-spinning.
    #[must_use]
    pub fn next_wakeup(&self, now: Instant) -> Option<Duration> {
        self.tracker.next_wakeup(now)
    }

    /// Resets any open circuit breaker or backoff state, terminates any running child cleanly,
    /// and immediately spawns a fresh `kylver-shell` process.
    ///
    /// # Errors
    /// Returns an error if shell ownership is [`ShellOwnershipMode::ExternalSystemd`] or
    /// [`ShellOwnershipMode::Disabled`], if the supervisor is shutting down, or if spawning the
    /// replacement process fails.
    pub fn force_restart(
        &mut self,
        display: &DisplayHandle,
        socket_name: &str,
        extra_env: &[(String, String)],
        now: Instant,
    ) -> anyhow::Result<()> {
        match self.tracker.mode {
            ShellOwnershipMode::ExternalSystemd => {
                anyhow::bail!(
                    "shell is managed externally by systemd; run `systemctl --user restart kylver-shell.service`"
                );
            }
            ShellOwnershipMode::Disabled => {
                anyhow::bail!("kylver-shell is disabled (--no-shell)");
            }
            ShellOwnershipMode::CompositorOwned => {}
        }

        if self.tracker.shutting_down {
            anyhow::bail!("compositor is shutting down");
        }

        if let Some(mut child) = self.child.take() {
            terminate_child(&mut child, FORCE_RESTART_STOP_GRACE);
        }
        self.tracker.reset_for_manual_restart();

        match spawn_trusted_shell_with_args(
            display,
            self.binary_hint.as_deref(),
            &[],
            socket_name,
            extra_env,
        ) {
            Ok((_client, child)) => {
                let pid = child.id();
                self.child = Some(child);
                self.tracker.note_running(pid, now, true);
                Ok(())
            }
            Err(err) => {
                let _ = self.tracker.record_failure(now);
                Err(err)
            }
        }
    }

    /// Gracefully stops any supervised `kylver-shell` child process (`SIGTERM` via safe
    /// `rustix::process::kill_process`, polling `try_wait()` up to `grace`, then escalating to
    /// `SIGKILL` + blocking `wait()`) and suppresses all future automatic restarts.
    pub fn shutdown(&mut self, grace: Duration) {
        self.tracker.mark_shutdown();
        if let Some(mut child) = self.child.take() {
            terminate_child(&mut child, grace);
        }
    }
}

impl Drop for ShellSupervisor {
    fn drop(&mut self) {
        if self.child.is_some() {
            self.shutdown(Duration::from_millis(500));
        }
    }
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
            "failed to send SIGTERM to kylver-shell child"
        );
    }

    if wait_for_exit(child, grace) {
        return;
    }

    warn!(
        pid = child.id(),
        grace_ms = grace.as_millis(),
        "kylver-shell did not exit within grace period; escalating to SIGKILL"
    );
    if pid.is_none_or(|pid| kill_process(pid, Signal::KILL).is_err()) {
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
                    "failed to poll kylver-shell child during shutdown"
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
        path::Path,
        time::{Duration, Instant},
    };

    use kylver_core::Size;
    use smithay::reexports::wayland_server::Display;

    use super::{
        ShellOwnershipMode, ShellSupervisor, SupervisorPolicy, SupervisorPollOutcome,
        SupervisorStatus, SupervisorTracker,
    };
    use crate::state::KylverState;

    #[test]
    fn default_policy_backoff_schedule_doubles_from_250ms_to_4s_cap() {
        let policy = SupervisorPolicy::default();
        assert_eq!(policy.backoff_for_attempt(1), Duration::from_millis(250));
        assert_eq!(policy.backoff_for_attempt(2), Duration::from_millis(500));
        assert_eq!(policy.backoff_for_attempt(3), Duration::from_secs(1));
        assert_eq!(policy.backoff_for_attempt(4), Duration::from_secs(2));
        assert_eq!(policy.backoff_for_attempt(5), Duration::from_secs(4));
        assert_eq!(policy.backoff_for_attempt(6), Duration::from_secs(4));
        assert_eq!(policy.backoff_for_attempt(100), Duration::from_secs(4));
    }

    #[test]
    fn tracker_backoff_progression_and_healthy_uptime_reset() {
        let policy = SupervisorPolicy {
            max_crashes_in_window: 10,
            ..SupervisorPolicy::default()
        };
        let mut tracker = SupervisorTracker::new(ShellOwnershipMode::CompositorOwned, policy);
        let t0 = Instant::now();

        let expected = [
            Duration::from_millis(250),
            Duration::from_millis(500),
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::from_secs(4),
            Duration::from_secs(4),
        ];

        let mut now = t0;
        for (idx, &expected_backoff) in expected.iter().enumerate() {
            let attempt_num = u32::try_from(idx + 1).expect("small test index");
            tracker.note_running(1000 + attempt_num, now, idx > 0);
            now += Duration::from_secs(1);

            let outcome = tracker.record_failure(now);
            assert_eq!(
                outcome,
                SupervisorPollOutcome::ScheduledRestart {
                    attempt: attempt_num,
                    backoff: expected_backoff,
                }
            );
            assert_eq!(tracker.next_wakeup(now), Some(expected_backoff));
            assert!(!tracker.is_respawn_due(now));

            now += expected_backoff;
            assert_eq!(tracker.next_wakeup(now), Some(Duration::ZERO));
            assert!(tracker.is_respawn_due(now));
        }

        // Run healthy for >= 30s, then crash: backoff must reset back to attempt 1 (250ms).
        tracker.note_running(2000, now, true);
        now += Duration::from_secs(30);
        let outcome = tracker.record_failure(now);
        assert_eq!(
            outcome,
            SupervisorPollOutcome::ScheduledRestart {
                attempt: 1,
                backoff: Duration::from_millis(250),
            }
        );
    }

    #[test]
    fn tracker_opens_circuit_breaker_on_fifth_crash_within_60s_and_resets_on_manual_restart() {
        let policy = SupervisorPolicy::default();
        let mut tracker = SupervisorTracker::new(ShellOwnershipMode::CompositorOwned, policy);
        let t0 = Instant::now();

        let mut now = t0;
        for idx in 1..=4_u32 {
            tracker.note_running(100 + idx, now, idx > 1);
            now += Duration::from_secs(2);
            let outcome = tracker.record_failure(now);
            assert!(
                matches!(outcome, SupervisorPollOutcome::ScheduledRestart { attempt, .. } if attempt == idx),
                "crash {idx} should schedule backoff, got {outcome:?}"
            );
            now += policy.backoff_for_attempt(idx);
        }

        // 5th crash inside the 60s window opens the circuit breaker.
        tracker.note_running(105, now, true);
        now += Duration::from_secs(2);
        assert_eq!(
            tracker.record_failure(now),
            SupervisorPollOutcome::CircuitOpened {
                crashes_in_window: 5,
            }
        );
        assert_eq!(
            tracker.status,
            SupervisorStatus::CircuitOpen {
                crashes_in_window: 5,
            }
        );
        assert_eq!(tracker.status.as_str(), "circuit-open");
        assert_eq!(tracker.next_wakeup(now), None);
        assert!(!tracker.is_respawn_due(now + Duration::from_secs(300)));

        // Manual restart clears crash history and backoff state.
        tracker.reset_for_manual_restart();
        assert_eq!(tracker.status, SupervisorStatus::Idle);
        tracker.note_running(200, now, true);
        now += Duration::from_secs(1);
        assert_eq!(
            tracker.record_failure(now),
            SupervisorPollOutcome::ScheduledRestart {
                attempt: 1,
                backoff: Duration::from_millis(250),
            }
        );
    }

    #[test]
    fn tracker_prunes_crashes_older_than_60s_sliding_window() {
        let policy = SupervisorPolicy::default();
        let mut tracker = SupervisorTracker::new(ShellOwnershipMode::CompositorOwned, policy);
        let t0 = Instant::now();

        // 4 crashes spaced 1s apart starting at t0.
        let mut now = t0;
        for idx in 1..=4_u32 {
            tracker.note_running(300 + idx, now, idx > 1);
            now += Duration::from_secs(1);
            let outcome = tracker.record_failure(now);
            assert!(matches!(
                outcome,
                SupervisorPollOutcome::ScheduledRestart { .. }
            ));
            now += Duration::from_secs(1);
        }

        // Jump past the 60s crash window from all previous crashes: 5th crash must NOT trip breaker.
        now = t0 + Duration::from_secs(70);
        tracker.note_running(305, now, true);
        now += Duration::from_secs(1);
        assert_eq!(
            tracker.record_failure(now),
            SupervisorPollOutcome::ScheduledRestart {
                attempt: 5,
                backoff: Duration::from_secs(4),
            }
        );
    }

    #[test]
    fn disabled_and_external_modes_never_spawn_and_reject_force_restart() {
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let dh = display.handle();
        let now = Instant::now();

        let mut disabled = ShellSupervisor::with_defaults(ShellOwnershipMode::Disabled, None);
        assert_eq!(disabled.status(), SupervisorStatus::Disabled);
        assert_eq!(disabled.mode().as_str(), "disabled");
        disabled.start_initial(&dh, "wayland-test", &[], now);
        assert_eq!(disabled.status(), SupervisorStatus::Disabled);
        assert_eq!(
            disabled.poll(&dh, "wayland-test", &[], now),
            SupervisorPollOutcome::Unchanged
        );
        assert_eq!(disabled.next_wakeup(now), None);
        let err = disabled
            .force_restart(&dh, "wayland-test", &[], now)
            .expect_err("Disabled mode must reject force_restart");
        assert!(err.to_string().contains("--no-shell"));

        let mut external =
            ShellSupervisor::with_defaults(ShellOwnershipMode::ExternalSystemd, None);
        assert_eq!(external.status(), SupervisorStatus::External);
        assert_eq!(external.mode().as_str(), "external-systemd");
        assert_eq!(external.status().as_str(), "external");
        external.start_initial(&dh, "wayland-test", &[], now);
        assert_eq!(external.status(), SupervisorStatus::External);
        assert_eq!(
            external.poll(&dh, "wayland-test", &[], now),
            SupervisorPollOutcome::Unchanged
        );
        let err = external
            .force_restart(&dh, "wayland-test", &[], now)
            .expect_err("ExternalSystemd mode must reject force_restart");
        assert!(
            err.to_string()
                .contains("systemctl --user restart kylver-shell.service")
        );
    }

    #[test]
    fn live_supervisor_handles_crash_backoff_respawn_force_restart_and_shutdown() {
        if !Path::new("/bin/false").exists() || !Path::new("/bin/sleep").exists() {
            return;
        }

        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let _state = KylverState::new(
            display.handle(),
            "kylver-supervisor-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        let dh = display.handle();

        verify_crash_and_respawn(&dh);
        verify_manual_restart(&dh);
    }

    fn verify_crash_and_respawn(dh: &super::DisplayHandle) {
        // 1. Spawn `/bin/false` which exits immediately; verify poll schedules 250ms backoff and
        //    respawns once injected clock advances.
        let mut sup = ShellSupervisor::new(
            ShellOwnershipMode::CompositorOwned,
            Some(Path::new("/bin/false").to_path_buf()),
            SupervisorPolicy::default(),
        );
        let t0 = Instant::now();
        sup.start_initial(
            dh,
            "kylver-supervisor-test",
            &[("XDG_CURRENT_DESKTOP".to_owned(), "kylver".to_owned())],
            t0,
        );
        assert!(matches!(sup.status(), SupervisorStatus::Running { .. }));
        assert_eq!(sup.restart_count(), 0);

        // Wait briefly for `/bin/false` to exit, then poll at injected `t1`.
        let t1 = t0 + Duration::from_secs(1);
        let mut scheduled = None;
        for _ in 0..50 {
            match sup.poll(dh, "kylver-supervisor-test", &[], t1) {
                SupervisorPollOutcome::Unchanged => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                other => {
                    scheduled = Some(other);
                    break;
                }
            }
        }
        assert_eq!(
            scheduled,
            Some(SupervisorPollOutcome::ScheduledRestart {
                attempt: 1,
                backoff: Duration::from_millis(250),
            })
        );
        assert_eq!(
            sup.next_wakeup(t1 + Duration::from_millis(100)),
            Some(Duration::from_millis(150))
        );
        assert_eq!(
            sup.poll(
                dh,
                "kylver-supervisor-test",
                &[],
                t1 + Duration::from_millis(100)
            ),
            SupervisorPollOutcome::Unchanged
        );

        // Advance injected clock to `t1 + 250ms`: supervisor respawns and increments restart_count.
        let respawn_outcome = sup.poll(
            dh,
            "kylver-supervisor-test",
            &[],
            t1 + Duration::from_millis(250),
        );
        assert!(matches!(
            respawn_outcome,
            SupervisorPollOutcome::Respawned {
                restart_count: 1,
                ..
            }
        ));
        assert_eq!(sup.restart_count(), 1);
        sup.shutdown(Duration::from_secs(1));
        assert_eq!(sup.status(), SupervisorStatus::Idle);
    }

    fn verify_manual_restart(dh: &super::DisplayHandle) {
        let mut live_sup = ShellSupervisor::new(
            ShellOwnershipMode::CompositorOwned,
            Some(Path::new("/bin/sleep").to_path_buf()),
            SupervisorPolicy::default(),
        );
        // `/bin/sleep` with no args exits quickly; use `/bin/sh` only in dedicated shutdown test
        // below, or verify `force_restart` after circuit breaker opens.
        let t2 = Instant::now();
        live_sup.tracker.status = SupervisorStatus::CircuitOpen {
            crashes_in_window: 5,
        };
        live_sup
            .force_restart(dh, "kylver-supervisor-test", &[], t2)
            .expect("force_restart resets open circuit breaker");
        assert!(matches!(
            live_sup.status(),
            SupervisorStatus::Running { .. }
        ));
        assert_eq!(live_sup.restart_count(), 1);
        live_sup.shutdown(Duration::from_secs(1));
        assert_eq!(live_sup.status(), SupervisorStatus::Idle);
    }

    #[test]
    fn shutdown_terminates_running_child_and_escalates_sigkill_after_grace() {
        if !Path::new("/bin/sh").exists() || !Path::new("/bin/sleep").exists() {
            return;
        }
        // 1. Normal child exits promptly on SIGTERM without waiting the full grace window.
        let mut polite = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep helper");
        let start = Instant::now();
        super::terminate_child(&mut polite, Duration::from_secs(2));
        assert!(
            matches!(polite.try_wait(), Ok(Some(_))),
            "polite child must be reaped after SIGTERM"
        );
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "polite child should exit on SIGTERM without exhausting 2s grace"
        );

        // 2. Child that ignores SIGTERM (SIG_IGN inherited across `exec`) escalates to SIGKILL and
        //    is reaped cleanly after the short grace period.
        let mut stubborn = std::process::Command::new("/bin/sh")
            .args(["-c", "trap '' TERM; exec sleep 30"])
            .spawn()
            .expect("spawn sigterm-ignoring helper");
        std::thread::sleep(Duration::from_millis(50));

        super::terminate_child(&mut stubborn, Duration::from_millis(50));
        assert!(
            matches!(stubborn.try_wait(), Ok(Some(_))),
            "stubborn child must be fully reaped after SIGKILL escalation"
        );
    }

    #[test]
    fn start_initial_is_idempotent_and_shutdown_suppresses_pending_backoff_restarts() {
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let dh = display.handle();
        let t0 = Instant::now();

        let mut sup = ShellSupervisor::with_defaults(
            ShellOwnershipMode::CompositorOwned,
            Some(Path::new("/nonexistent/kylver-shell-missing-bin").to_path_buf()),
        );
        sup.start_initial(&dh, "wayland-test", &[], t0);
        let first_status = sup.status();
        assert!(matches!(
            first_status,
            SupervisorStatus::BackoffPending { attempt: 1, .. }
        ));

        // Second `start_initial` while in BackoffPending must be a no-op.
        sup.start_initial(&dh, "wayland-test", &[], t0 + Duration::from_millis(10));
        assert_eq!(sup.status(), first_status);

        // `shutdown` cancels pending backoff and prevents any further respawns or force_restart.
        sup.shutdown(Duration::from_millis(50));
        assert_eq!(sup.status(), SupervisorStatus::Idle);
        assert_eq!(sup.next_wakeup(t0 + Duration::from_secs(10)), None);
        assert_eq!(
            sup.poll(&dh, "wayland-test", &[], t0 + Duration::from_secs(10)),
            SupervisorPollOutcome::Unchanged
        );
        let err = sup
            .force_restart(&dh, "wayland-test", &[], t0 + Duration::from_secs(10))
            .expect_err("force_restart after shutdown must fail");
        assert!(err.to_string().contains("shutting down"));
    }
}
