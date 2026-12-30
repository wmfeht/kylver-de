// SPDX-License-Identifier: MIT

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

const FORCE_RESTART_STOP_GRACE: Duration = Duration::from_secs(2);

const SHUTDOWN_POLL_INTERVAL: Duration = Duration::from_millis(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShellOwnershipMode {
    #[default]
    CompositorOwned,
    ExternalSystemd,
    Disabled,
}

impl ShellOwnershipMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CompositorOwned => "compositor-owned",
            Self::ExternalSystemd => "external-systemd",
            Self::Disabled => "disabled",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SupervisorPolicy {
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
    pub healthy_reset_window: Duration,
    pub crash_window: Duration,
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
    #[must_use]
    pub fn backoff_for_attempt(&self, attempt: u32) -> Duration {
        let shift = attempt.saturating_sub(1).min(30);
        let factor = 1_u32.checked_shl(shift).unwrap_or(u32::MAX);
        self.initial_backoff
            .saturating_mul(factor)
            .min(self.max_backoff)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupervisorStatus {
    Disabled,
    External,
    Idle,
    Running { pid: u32 },
    BackoffPending { attempt: u32, restart_at: Instant },
    CircuitOpen { crashes_in_window: usize },
}

impl SupervisorStatus {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupervisorPollOutcome {
    Unchanged,
    ScheduledRestart { attempt: u32, backoff: Duration },
    Respawned { pid: u32, restart_count: u32 },
    CircuitOpened { crashes_in_window: usize },
}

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

    fn set_mode(&mut self, mode: ShellOwnershipMode) {
        self.mode = mode;
        self.reset_for_manual_restart();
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

pub struct ShellSupervisor {
    tracker: SupervisorTracker,
    binary_hint: Option<PathBuf>,
    child: Option<Child>,
}

impl ShellSupervisor {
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

    #[must_use]
    pub fn with_defaults(mode: ShellOwnershipMode, binary_hint: Option<PathBuf>) -> Self {
        Self::new(mode, binary_hint, SupervisorPolicy::default())
    }

    #[must_use]
    pub const fn mode(&self) -> ShellOwnershipMode {
        self.tracker.mode
    }

    #[must_use]
    pub const fn policy(&self) -> SupervisorPolicy {
        self.tracker.policy
    }

    #[must_use]
    pub const fn status(&self) -> SupervisorStatus {
        self.tracker.status
    }

    #[must_use]
    pub const fn restart_count(&self) -> u32 {
        self.tracker.restart_count
    }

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

    #[must_use]
    pub fn next_wakeup(&self, now: Instant) -> Option<Duration> {
        self.tracker.next_wakeup(now)
    }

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

    pub fn set_mode(
        &mut self,
        mode: ShellOwnershipMode,
        display: &DisplayHandle,
        socket_name: &str,
        extra_env: &[(String, String)],
        now: Instant,
    ) -> bool {
        let prev = self.tracker.mode;
        if prev == mode {
            return false;
        }
        if prev == ShellOwnershipMode::CompositorOwned
            && let Some(mut child) = self.child.take()
        {
            terminate_child(&mut child, FORCE_RESTART_STOP_GRACE);
        }
        if prev == ShellOwnershipMode::ExternalSystemd && mode == ShellOwnershipMode::Disabled {
            info!(
                "kylver-shell disabled via config under external-systemd ownership; run `systemctl --user disable --now kylver-shell.service` to stop and disable the unit"
            );
        }
        self.tracker.set_mode(mode);
        if mode == ShellOwnershipMode::CompositorOwned && !self.tracker.shutting_down {
            self.start_initial(display, socket_name, extra_env, now);
        }
        true
    }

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

    #[test]
    fn set_mode_handles_compositor_owned_and_external_systemd_transitions() {
        let mut display: Display<KylverState> = Display::new().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "wayland-mode-transition-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        let mut dh = display.handle();
        let now = Instant::now();

        let mut sup = ShellSupervisor::with_defaults(
            ShellOwnershipMode::Disabled,
            Some(Path::new("/nonexistent/kylver-shell-mode-test").to_path_buf()),
        );
        assert!(sup.set_mode(
            ShellOwnershipMode::ExternalSystemd,
            &dh,
            "wayland-mode-transition-test",
            &[],
            now,
        ));
        assert_eq!(sup.mode(), ShellOwnershipMode::ExternalSystemd);
        assert_eq!(sup.status(), SupervisorStatus::External);
        assert!(!sup.set_mode(
            ShellOwnershipMode::ExternalSystemd,
            &dh,
            "wayland-mode-transition-test",
            &[],
            now,
        ));

        state.shell_ownership_mode = ShellOwnershipMode::ExternalSystemd;
        state.base_shell_ownership = ShellOwnershipMode::ExternalSystemd;
        state.default_top_inset = 32;
        state.sync_output_exclusive_insets();
        let focused = state.core.focused_output();
        assert_eq!(
            state
                .core
                .output(focused)
                .expect("focused output")
                .insets
                .top,
            32
        );

        let (server_sock, client_sock) =
            std::os::unix::net::UnixStream::pair().expect("unix stream pair");
        let _client = dh
            .insert_client(
                server_sock,
                std::sync::Arc::new(crate::state::ClientState::trusted_external_shell(1)),
            )
            .expect("insert trusted shell client");
        let conn = wayland_client::Connection::from_socket(client_sock).expect("client conn");
        let mut queue = conn.new_event_queue::<BindShellClient>();
        let qh = queue.handle();
        let mut client_state = BindShellClient::default();
        let _reg = conn.display().get_registry(&qh, ());
        queue.flush().expect("flush registry");
        display.dispatch_clients(&mut state).expect("dispatch 1");
        display.flush_clients().expect("flush 1");
        queue.dispatch_pending(&mut client_state).expect("read 1");
        let _ = queue.prepare_read().and_then(|g| g.read().ok());
        queue.dispatch_pending(&mut client_state).expect("read 2");
        let _ = conn.flush();
        display.dispatch_clients(&mut state).expect("dispatch 2");
        assert!(
            state.shell.is_connected(),
            "trusted external shell should bind KylverShellManagerV1"
        );

        state.pending_shell_ownership_mode = Some(ShellOwnershipMode::Disabled);
        let changed = crate::poll_shell_supervisor(
            &mut sup,
            &mut state,
            crate::ShellPollContext {
                display_handle: &dh,
                socket_name: "wayland-mode-transition-test",
                extra_env: &[],
                notify_systemd: false,
            },
        );
        assert!(changed);
        assert_eq!(sup.mode(), ShellOwnershipMode::Disabled);
        assert_eq!(state.shell_ownership_mode, ShellOwnershipMode::Disabled);
        assert!(!state.shell.is_connected());
        assert_eq!(
            state
                .core
                .output(focused)
                .expect("focused output")
                .insets
                .top,
            0
        );
        display
            .dispatch_clients(&mut state)
            .expect("dispatch after kill");
        assert!(!state.shell.is_connected());

        if Path::new("/bin/sleep").exists() {
            let mut owned = ShellSupervisor::with_defaults(
                ShellOwnershipMode::Disabled,
                Some(Path::new("/bin/sleep").to_path_buf()),
            );
            assert!(owned.set_mode(
                ShellOwnershipMode::CompositorOwned,
                &dh,
                "wayland-mode-transition-test",
                &[],
                now,
            ));
            assert!(matches!(owned.status(), SupervisorStatus::Running { .. }));
            assert!(owned.set_mode(
                ShellOwnershipMode::Disabled,
                &dh,
                "wayland-mode-transition-test",
                &[],
                now,
            ));
            assert_eq!(owned.status(), SupervisorStatus::Disabled);
            assert!(owned.child.is_none());
        }
    }

    #[derive(Default)]
    struct BindShellClient {
        bound: bool,
    }

    impl wayland_client::Dispatch<wayland_client::protocol::wl_registry::WlRegistry, ()>
        for BindShellClient
    {
        fn event(
            state: &mut Self,
            registry: &wayland_client::protocol::wl_registry::WlRegistry,
            event: wayland_client::protocol::wl_registry::Event,
            (): &(),
            _: &wayland_client::Connection,
            qh: &wayland_client::QueueHandle<Self>,
        ) {
            if let wayland_client::protocol::wl_registry::Event::Global {
                name,
                interface,
                version,
            } = event
                && interface == "kylver_shell_manager_v1"
            {
                let _mgr: kylver_protocol::wayland::client::kylver_shell_manager_v1::KylverShellManagerV1 =
                    registry.bind(name, version.min(1), qh, ());
                state.bound = true;
            }
        }
    }

    impl
        wayland_client::Dispatch<
            kylver_protocol::wayland::client::kylver_shell_manager_v1::KylverShellManagerV1,
            (),
        > for BindShellClient
    {
        fn event(
            _: &mut Self,
            _: &kylver_protocol::wayland::client::kylver_shell_manager_v1::KylverShellManagerV1,
            _: kylver_protocol::wayland::client::kylver_shell_manager_v1::Event,
            (): &(),
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
        }
    }
}
