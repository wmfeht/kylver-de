// SPDX-License-Identifier: MIT

use std::{
    path::{Path, PathBuf},
    process::{Child, ExitStatus, Stdio},
    time::{Duration, Instant},
};

use kylver_core::SessionLockPhase;
use kylver_tokens::LockerCommandConfig;
use rustix::process::{Pid, Signal, kill_process};
use tracing::{debug, info, warn};

use crate::{shell_protocol::resolve_shell_binary, state::KylverState};

const SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_millis(10);

pub const DEFAULT_LOCKER_BACKOFF_SCHEDULE: [Duration; 5] = [
    Duration::from_millis(200),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(3),
];

pub const DEFAULT_LOCKER_HEALTHY_RESET_WINDOW: Duration = Duration::from_secs(5);

pub const DEFAULT_LOCKER_UNHEALTHY_COMMIT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockerSupervisorPolicy {
    pub backoff_schedule: [Duration; 5],
    pub healthy_reset_window: Duration,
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
    #[must_use]
    pub fn backoff_for_attempt(&self, attempt: u32) -> Duration {
        let idx = usize::try_from(attempt.saturating_sub(1))
            .unwrap_or(usize::MAX)
            .min(self.backoff_schedule.len().saturating_sub(1));
        self.backoff_schedule[idx]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockerSupervisorStatus {
    Idle,
    Running { pid: u32 },
    BackoffPending { attempt: u32, restart_at: Instant },
    ShuttingDown,
}

impl LockerSupervisorStatus {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockerDecision {
    Idle,
    SpawnNow,
    WaitBackoff { attempt: u32, remaining: Duration },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockerPollOutcome {
    Unchanged,
    Spawned { pid: u32, spawn_count: u32 },
    ScheduledRetry { attempt: u32, backoff: Duration },
    ReapedClean,
}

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

    #[must_use]
    pub const fn policy(&self) -> LockerSupervisorPolicy {
        self.policy
    }

    #[must_use]
    pub const fn status(&self) -> LockerSupervisorStatus {
        self.status
    }

    #[must_use]
    pub const fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }

    #[must_use]
    pub const fn spawn_count(&self) -> u32 {
        self.spawn_count
    }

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

    pub fn note_spawned(&mut self, pid: u32) -> LockerPollOutcome {
        self.spawn_count = self.spawn_count.saturating_add(1);
        self.unsecure_since = None;
        self.status = LockerSupervisorStatus::Running { pid };
        LockerPollOutcome::Spawned {
            pid,
            spawn_count: self.spawn_count,
        }
    }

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

    pub fn mark_shutdown(&mut self) {
        self.shutting_down = true;
        self.secure_since = None;
        self.unsecure_since = None;
        self.status = LockerSupervisorStatus::ShuttingDown;
    }
}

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
    #[must_use]
    pub fn new(binary_hint: Option<PathBuf>, policy: LockerSupervisorPolicy) -> Self {
        Self {
            tracker: LockerSupervisorTracker::new(policy),
            binary_hint,
            extra_args: Vec::new(),
            child: None,
        }
    }

    #[must_use]
    pub fn with_defaults(binary_hint: Option<PathBuf>) -> Self {
        Self::new(binary_hint, LockerSupervisorPolicy::default())
    }

    #[must_use]
    pub fn with_extra_args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.extra_args.extend(args.into_iter().map(Into::into));
        self
    }

    #[must_use]
    pub const fn policy(&self) -> LockerSupervisorPolicy {
        self.tracker.policy()
    }

    #[must_use]
    pub const fn status(&self) -> LockerSupervisorStatus {
        self.tracker.status()
    }

    #[must_use]
    pub const fn spawn_count(&self) -> u32 {
        self.tracker.spawn_count()
    }

    #[must_use]
    pub fn child_pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    #[must_use]
    pub fn next_deadline(&self, now: Instant) -> Option<Duration> {
        self.tracker.next_deadline(now)
    }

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
                if matches!(state.locker_command_config, LockerCommandConfig::Disabled) {
                    return LockerPollOutcome::Unchanged;
                }
                let result = spawn_locker_process(
                    &state.locker_command_config,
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

fn build_locker_command(
    command_config: &LockerCommandConfig,
    binary_hint: Option<&Path>,
    extra_args: &[String],
    socket_name: &str,
    extra_env: &[(String, String)],
) -> Option<std::process::Command> {
    let mut cmd = match command_config {
        LockerCommandConfig::BuiltinShell => {
            let binary = resolve_shell_binary(binary_hint);
            let mut cmd = crate::rlimit::command(&binary);
            cmd.arg("--locker").args(extra_args);
            cmd
        }
        LockerCommandConfig::CustomCommand { program, args } => {
            let mut cmd = crate::rlimit::command(program);
            cmd.args(args);
            cmd
        }
        LockerCommandConfig::Disabled => return None,
    };

    let xcursor_size = crate::cursor_theme::effective_cursor_size().to_string();
    let xcursor_theme = crate::cursor_theme::effective_cursor_theme_name();
    cmd.stdin(Stdio::null())
        .env("WAYLAND_DISPLAY", socket_name)
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XCURSOR_SIZE", xcursor_size)
        .env("XCURSOR_THEME", xcursor_theme)
        .env_remove("WAYLAND_SOCKET")
        .env_remove("DISPLAY")
        .env_remove("__GL_4718a5");

    for (key, value) in extra_env {
        if !matches!(
            key.as_str(),
            "WAYLAND_SOCKET" | "WAYLAND_DISPLAY" | "DISPLAY" | "__GL_4718a5"
        ) {
            cmd.env(key, value);
        }
    }

    if matches!(command_config, LockerCommandConfig::CustomCommand { .. }) {
        // Custom external lockers must not inherit compositor allocator overrides.
        crate::state::scrub_user_app_env(&mut cmd);
    }

    Some(cmd)
}

fn spawn_locker_process(
    command_config: &LockerCommandConfig,
    binary_hint: Option<&Path>,
    extra_args: &[String],
    socket_name: &str,
    extra_env: &[(String, String)],
) -> std::io::Result<Child> {
    let Some(mut cmd) = build_locker_command(
        command_config,
        binary_hint,
        extra_args,
        socket_name,
        extra_env,
    ) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "locker spawning is disabled",
        ));
    };
    let binary = cmd.get_program().to_owned();
    let child = cmd.spawn()?;
    info!(
        binary = %Path::new(&binary).display(),
        pid = child.id(),
        wayland_display = socket_name,
        is_custom = matches!(command_config, LockerCommandConfig::CustomCommand { .. }),
        extra_args = ?extra_args,
        "spawned isolated session locker"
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

    #[test]
    fn locker_command_scrubs_nvidia_workaround_and_keeps_malloc_tuning() {
        let extra_env = vec![
            ("__GL_4718a5".to_owned(), "0".to_owned()),
            ("MALLOC_ARENA_MAX".to_owned(), "2".to_owned()),
        ];
        let cmd = super::build_locker_command(
            &kylver_tokens::LockerCommandConfig::BuiltinShell,
            Some(std::path::Path::new("/usr/bin/kylver-shell")),
            &[],
            "wayland-locker-env-test",
            &extra_env,
        )
        .expect("builtin locker command");
        let envs: Vec<_> = cmd.get_envs().collect();
        assert!(
            envs.iter()
                .any(|(k, v)| *k == std::ffi::OsStr::new("__GL_4718a5") && v.is_none()),
            "locker spawn must strip __GL_4718a5 and ignore extra_env override"
        );
        assert!(
            !envs
                .iter()
                .any(|(k, v)| { *k == std::ffi::OsStr::new("MALLOC_ARENA_MAX") && v.is_none() }),
            "locker spawn must preserve MALLOC_ARENA_MAX"
        );
        assert!(
            !envs.iter().any(|(k, v)| {
                *k == std::ffi::OsStr::new("MALLOC_MMAP_THRESHOLD_") && v.is_none()
            }),
            "locker spawn must preserve MALLOC_MMAP_THRESHOLD_"
        );
    }

    #[test]
    fn custom_locker_command_omits_locker_flag_and_scrubs_allocator_env() {
        let extra_env = vec![
            ("MALLOC_ARENA_MAX".to_owned(), "2".to_owned()),
            ("MALLOC_MMAP_THRESHOLD_".to_owned(), "65536".to_owned()),
            ("CUSTOM_FLAG".to_owned(), "1".to_owned()),
        ];
        let custom = kylver_tokens::LockerCommandConfig::CustomCommand {
            program: "/usr/bin/hyprlock".to_owned(),
            args: vec!["--grace".to_owned(), "5".to_owned()],
        };
        let cmd = super::build_locker_command(
            &custom,
            Some(std::path::Path::new("/usr/bin/kylver-shell")),
            &["--ignored-builtin-arg".to_owned()],
            "wayland-custom-locker",
            &extra_env,
        )
        .expect("custom locker command");
        assert_eq!(cmd.get_program(), std::ffi::OsStr::new("/usr/bin/hyprlock"));
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(
            args,
            vec![std::ffi::OsStr::new("--grace"), std::ffi::OsStr::new("5")]
        );
        let envs: Vec<_> = cmd.get_envs().collect();
        for key in ["MALLOC_ARENA_MAX", "MALLOC_MMAP_THRESHOLD_", "__GL_4718a5"] {
            assert!(
                envs.iter()
                    .any(|(k, v)| *k == std::ffi::OsStr::new(key) && v.is_none()),
                "custom locker must scrub {key}"
            );
        }
        assert!(
            envs.iter().any(|(k, v)| {
                *k == std::ffi::OsStr::new("CUSTOM_FLAG") && *v == Some(std::ffi::OsStr::new("1"))
            }),
            "custom locker must keep unrelated session env"
        );
        assert!(
            super::build_locker_command(
                &kylver_tokens::LockerCommandConfig::Disabled,
                None,
                &[],
                "wayland-disabled-locker",
                &[],
            )
            .is_none()
        );
    }

    #[test]
    fn disabled_locker_command_does_not_spawn_or_schedule_backoff() {
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "wayland-locker-disabled-test".to_owned(),
            Size::new(1280, 720),
            true,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        state.locker_command_config = kylver_tokens::LockerCommandConfig::Disabled;
        state.dispatch(Action::LockSession);

        let mut supervisor = LockerSupervisor::with_defaults(Some(PathBuf::from("/bin/false")));
        let outcome = supervisor.poll(
            &mut state,
            "wayland-locker-disabled-test",
            &[],
            Instant::now(),
        );
        assert_eq!(outcome, LockerPollOutcome::Unchanged);
        assert_eq!(supervisor.status(), LockerSupervisorStatus::Idle);
        assert!(supervisor.child_pid().is_none());
    }
}
