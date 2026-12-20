// SPDX-License-Identifier: MIT

//! Bounded restart policy and state machine for XWayland.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use tracing::{info, warn};

/// Bounded exponential-backoff and sliding-window circuit-breaker policy governing automatic
/// `Xwayland` crash recovery in [`XWaylandSupervisor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XWaylandRestartPolicy {
    /// Backoff delay before the first restart attempt (`500ms` by default).
    pub initial_backoff: Duration,
    /// Upper bound on exponential restart backoff (`8s` by default).
    pub max_backoff: Duration,
    /// Continuous healthy runtime required after readiness before the consecutive failure streak
    /// resets (`30s` by default).
    pub healthy_reset_window: Duration,
    /// Maximum restarts allowed within [`Self::crash_window`] before the circuit breaker opens
    /// (`5` by default). Set to `0` to disable circuit-breaker tripping.
    pub max_restarts_in_window: usize,
    /// Sliding time window used to count recent restarts for circuit-breaker tripping (`60s` by
    /// default).
    pub crash_window: Duration,
}

impl Default for XWaylandRestartPolicy {
    fn default() -> Self {
        Self {
            initial_backoff: Duration::from_millis(500),
            max_backoff: Duration::from_secs(8),
            healthy_reset_window: Duration::from_secs(30),
            max_restarts_in_window: 5,
            crash_window: Duration::from_secs(60),
        }
    }
}

impl XWaylandRestartPolicy {
    /// Computes the bounded exponential backoff delay for 1-based restart `attempt`.
    ///
    /// With default settings this produces `500ms`, `1s`, `2s`, `4s`, `8s`, `8s`, ...
    #[must_use]
    pub fn backoff_for_attempt(&self, attempt: u32) -> Duration {
        let shift = attempt.saturating_sub(1).min(30);
        let factor = 1_u32.checked_shl(shift).unwrap_or(u32::MAX);
        self.initial_backoff
            .saturating_mul(factor)
            .min(self.max_backoff)
    }
}

/// Live lifecycle status tracked by [`XWaylandSupervisor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XWaylandSupervisorStatus {
    /// `Xwayland` was spawned and is awaiting `XWaylandEvent::Ready` / `X11Wm` startup.
    Starting,
    /// `Xwayland` and [`smithay::xwayland::X11Wm`] are active and serving X11 clients.
    Running,
    /// Previous `Xwayland` instance exited unexpectedly; waiting until `restart_at` to respawn.
    BackoffPending {
        /// 1-based consecutive failure attempt number for the current backoff streak.
        attempt: u32,
        /// Monotonic timestamp when the respawn becomes due.
        restart_at: Instant,
    },
    /// Crash-loop circuit breaker opened after reaching the sliding-window restart cap;
    /// automatic respawns are halted.
    CircuitOpen {
        /// Number of restarts already recorded within [`XWaylandRestartPolicy::crash_window`].
        restarts_in_window: usize,
    },
    /// Intentional compositor shutdown is in progress; automatic restarts are permanently
    /// suppressed.
    Shutdown,
}

/// Outcome returned by [`XWaylandSupervisor::record_failure`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XWaylandRestartDecision {
    /// A respawn has been scheduled after the computed exponential `backoff`.
    Scheduled {
        /// 1-based consecutive failure attempt number for the current backoff streak.
        attempt: u32,
        /// Backoff delay before respawning `Xwayland`.
        backoff: Duration,
        /// Monotonic timestamp when the respawn becomes due.
        restart_at: Instant,
    },
    /// The sliding-window restart cap has been reached and automatic restarts are halted.
    CircuitOpened {
        /// Number of restarts already recorded within [`XWaylandRestartPolicy::crash_window`].
        restarts_in_window: usize,
    },
    /// Restart scheduling was suppressed because [`XWaylandSupervisor::shutdown`] was called.
    Suppressed,
}

/// Clock-injected bounded crash-recovery state machine for [`super::XWaylandHost`].
#[derive(Debug, Clone)]
pub struct XWaylandSupervisor {
    policy: XWaylandRestartPolicy,
    status: XWaylandSupervisorStatus,
    ready_at: Option<Instant>,
    consecutive_failures: u32,
    recent_restarts: VecDeque<Instant>,
    restart_count: u32,
    shutting_down: bool,
}

impl Default for XWaylandSupervisor {
    fn default() -> Self {
        Self::new(XWaylandRestartPolicy::default())
    }
}

impl XWaylandSupervisor {
    /// Creates a new [`XWaylandSupervisor`] in [`XWaylandSupervisorStatus::Starting`] with the
    /// given `policy`.
    #[must_use]
    pub fn new(policy: XWaylandRestartPolicy) -> Self {
        Self {
            policy,
            status: XWaylandSupervisorStatus::Starting,
            ready_at: None,
            consecutive_failures: 0,
            recent_restarts: VecDeque::new(),
            restart_count: 0,
            shutting_down: false,
        }
    }

    /// Returns the active [`XWaylandRestartPolicy`].
    #[must_use]
    pub const fn policy(&self) -> XWaylandRestartPolicy {
        self.policy
    }

    /// Returns the current [`XWaylandSupervisorStatus`].
    #[must_use]
    pub const fn status(&self) -> XWaylandSupervisorStatus {
        self.status
    }

    /// Returns `true` once [`Self::shutdown`] has been called.
    #[must_use]
    pub const fn is_shutting_down(&self) -> bool {
        self.shutting_down
    }

    /// Returns the cumulative number of `Xwayland` respawns recorded by this supervisor.
    #[must_use]
    pub const fn restart_count(&self) -> u32 {
        self.restart_count
    }

    /// Marks the currently spawned `Xwayland` instance as ready and serving
    /// [`smithay::xwayland::X11Wm`] at `now`.
    pub fn note_ready(&mut self, now: Instant) {
        if self.shutting_down {
            return;
        }
        self.ready_at = Some(now);
        self.status = XWaylandSupervisorStatus::Running;
    }

    /// Updates healthy-uptime bookkeeping while `Xwayland` is running, resetting the consecutive
    /// failure streak once continuous uptime reaches
    /// [`XWaylandRestartPolicy::healthy_reset_window`].
    pub fn note_healthy_tick(&mut self, now: Instant) {
        if self.shutting_down {
            return;
        }
        if let Some(ready_at) = self.ready_at
            && now.saturating_duration_since(ready_at) >= self.policy.healthy_reset_window
        {
            self.consecutive_failures = 0;
        }
    }

    /// Records an unexpected `Xwayland` startup error, X11WM disconnect, or failed respawn at
    /// `now` and decides whether to schedule a backed-off restart or open the circuit breaker.
    pub fn record_failure(&mut self, now: Instant) -> XWaylandRestartDecision {
        if self.shutting_down {
            self.status = XWaylandSupervisorStatus::Shutdown;
            return XWaylandRestartDecision::Suppressed;
        }

        if let XWaylandSupervisorStatus::CircuitOpen { restarts_in_window } = self.status {
            return XWaylandRestartDecision::CircuitOpened { restarts_in_window };
        }
        self.note_healthy_tick(now);
        self.ready_at = None;
        self.expire_old_restarts(now);
        let restarts_in_window = self.recent_restarts.len();
        if self.policy.max_restarts_in_window > 0
            && restarts_in_window >= self.policy.max_restarts_in_window
        {
            self.status = XWaylandSupervisorStatus::CircuitOpen { restarts_in_window };
            warn!(target: super::LOG_TARGET,
                restarts_in_window,
                window_secs = self.policy.crash_window.as_secs(),
                "XWayland crash-loop circuit breaker opened; automatic restarts halted"
            );
            return XWaylandRestartDecision::CircuitOpened { restarts_in_window };
        }

        self.recent_restarts.push_back(now);
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        let attempt = self.consecutive_failures;
        let backoff = self.policy.backoff_for_attempt(attempt);
        let restart_at = now.checked_add(backoff).unwrap_or(now);
        self.status = XWaylandSupervisorStatus::BackoffPending {
            attempt,
            restart_at,
        };
        info!(target: super::LOG_TARGET,
            attempt,
            backoff_ms = backoff.as_millis(),
            restarts_in_window = self.recent_restarts.len(),
            "scheduled supervised XWayland restart"
        );
        XWaylandRestartDecision::Scheduled {
            attempt,
            backoff,
            restart_at,
        }
    }

    fn expire_old_restarts(&mut self, now: Instant) {
        while let Some(&oldest) = self.recent_restarts.front() {
            if now.saturating_duration_since(oldest) >= self.policy.crash_window {
                let _ = self.recent_restarts.pop_front();
            } else {
                break;
            }
        }
    }

    /// Returns `true` when a scheduled restart backoff timer has elapsed at `now`.
    #[must_use]
    pub fn is_restart_due(&self, now: Instant) -> bool {
        if self.shutting_down {
            return false;
        }
        matches!(
            self.status,
            XWaylandSupervisorStatus::BackoffPending { restart_at, .. } if now >= restart_at
        )
    }

    /// Marks that a replacement `Xwayland` instance has been spawned and is awaiting readiness.
    pub fn note_respawned(&mut self, _now: Instant) {
        if self.shutting_down {
            return;
        }
        self.ready_at = None;
        self.restart_count = self.restart_count.saturating_add(1);
        self.status = XWaylandSupervisorStatus::Starting;
    }

    /// Returns the remaining duration until the next scheduled restart wakeup, or `None` when no
    /// backoff timer is pending.
    #[must_use]
    pub fn next_wakeup(&self, now: Instant) -> Option<Duration> {
        if self.shutting_down {
            return None;
        }
        match self.status {
            XWaylandSupervisorStatus::BackoffPending { restart_at, .. } => {
                Some(restart_at.saturating_duration_since(now))
            }
            _ => None,
        }
    }

    /// Marks the supervisor as shutting down, canceling any pending backoff timer and suppressing
    /// all future restarts.
    pub fn shutdown(&mut self) {
        self.shutting_down = true;
        self.ready_at = None;
        self.status = XWaylandSupervisorStatus::Shutdown;
    }
}
