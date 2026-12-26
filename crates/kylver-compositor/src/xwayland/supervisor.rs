// SPDX-License-Identifier: MIT

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use tracing::{info, warn};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XWaylandRestartPolicy {
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
    pub healthy_reset_window: Duration,
    pub max_restarts_in_window: usize,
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
pub enum XWaylandSupervisorStatus {
    Starting,
    Running,
    BackoffPending { attempt: u32, restart_at: Instant },
    CircuitOpen { restarts_in_window: usize },
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XWaylandRestartDecision {
    Scheduled {
        attempt: u32,
        backoff: Duration,
        restart_at: Instant,
    },
    CircuitOpened {
        restarts_in_window: usize,
    },
    Suppressed,
}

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

    #[must_use]
    pub const fn policy(&self) -> XWaylandRestartPolicy {
        self.policy
    }

    #[must_use]
    pub const fn status(&self) -> XWaylandSupervisorStatus {
        self.status
    }

    #[must_use]
    pub const fn is_shutting_down(&self) -> bool {
        self.shutting_down
    }

    #[must_use]
    pub const fn restart_count(&self) -> u32 {
        self.restart_count
    }

    pub fn note_ready(&mut self, now: Instant) {
        if self.shutting_down {
            return;
        }
        self.ready_at = Some(now);
        self.status = XWaylandSupervisorStatus::Running;
    }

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

    pub fn note_respawned(&mut self, _now: Instant) {
        if self.shutting_down {
            return;
        }
        self.ready_at = None;
        self.restart_count = self.restart_count.saturating_add(1);
        self.status = XWaylandSupervisorStatus::Starting;
    }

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

    pub fn shutdown(&mut self) {
        self.shutting_down = true;
        self.ready_at = None;
        self.status = XWaylandSupervisorStatus::Shutdown;
    }
}
