// SPDX-License-Identifier: MIT

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use kylver_compositor::xwayland::{
    XWaylandRestartDecision, XWaylandRestartPolicy, XWaylandSupervisor, XWaylandSupervisorStatus,
};
use tear_host::Failure;

pub struct SupervisorOracle {
    pub real: XWaylandSupervisor,
    policy: XWaylandRestartPolicy,
    base: Instant,
    elapsed_ms: u64,
    status: XWaylandSupervisorStatus,
    ready_at: Option<Instant>,
    consecutive_failures: u32,
    recent_restarts: VecDeque<Instant>,
    restart_count: u32,
    shutting_down: bool,
}

impl SupervisorOracle {
    pub fn new(policy: XWaylandRestartPolicy) -> Self {
        Self {
            real: XWaylandSupervisor::new(policy),
            policy,
            base: Instant::now(),
            elapsed_ms: 0,
            status: XWaylandSupervisorStatus::Starting,
            ready_at: None,
            consecutive_failures: 0,
            recent_restarts: VecDeque::new(),
            restart_count: 0,
            shutting_down: false,
        }
    }

    fn now(&self) -> Instant {
        self.base + Duration::from_millis(self.elapsed_ms)
    }

    pub fn advance_ms(&mut self, delta: u64) -> Result<(), Failure> {
        self.elapsed_ms = self.elapsed_ms.saturating_add(delta);
        self.verify()
    }

    pub fn note_ready(&mut self) -> Result<(), Failure> {
        let now = self.now();
        self.real.note_ready(now);
        if !self.shutting_down {
            self.ready_at = Some(now);
            self.status = XWaylandSupervisorStatus::Running;
        }
        self.verify()
    }

    pub fn note_healthy_tick(&mut self) -> Result<(), Failure> {
        let now = self.now();
        self.real.note_healthy_tick(now);
        self.apply_healthy_reset(now);
        self.verify()
    }

    fn apply_healthy_reset(&mut self, now: Instant) {
        if self.shutting_down {
            return;
        }
        if let Some(ready_at) = self.ready_at
            && now.saturating_duration_since(ready_at) >= self.policy.healthy_reset_window
        {
            self.consecutive_failures = 0;
        }
    }

    pub fn record_failure(&mut self) -> Result<(), Failure> {
        let now = self.now();
        let actual = self.real.record_failure(now);
        let expected = self.expected_failure(now);
        if actual != expected {
            return Err(Failure::assert(
                "xwayland-supervisor-decision",
                format!("record_failure returned {actual:?}, expected {expected:?}"),
            ));
        }
        self.verify()
    }

    fn expected_failure(&mut self, now: Instant) -> XWaylandRestartDecision {
        if self.shutting_down {
            self.status = XWaylandSupervisorStatus::Shutdown;
            return XWaylandRestartDecision::Suppressed;
        }
        if let XWaylandSupervisorStatus::CircuitOpen { restarts_in_window } = self.status {
            return XWaylandRestartDecision::CircuitOpened { restarts_in_window };
        }
        self.apply_healthy_reset(now);
        self.ready_at = None;
        self.prune_expired_restarts(now);
        if self.should_open_circuit() {
            let restarts_in_window = self.recent_restarts.len();
            self.status = XWaylandSupervisorStatus::CircuitOpen { restarts_in_window };
            return XWaylandRestartDecision::CircuitOpened { restarts_in_window };
        }
        self.schedule_restart(now)
    }

    fn prune_expired_restarts(&mut self, now: Instant) {
        while let Some(&oldest) = self.recent_restarts.front() {
            if now.saturating_duration_since(oldest) >= self.policy.crash_window {
                let _ = self.recent_restarts.pop_front();
            } else {
                break;
            }
        }
    }

    fn should_open_circuit(&self) -> bool {
        let limit = self.policy.max_restarts_in_window;
        limit > 0 && self.recent_restarts.len() >= limit
    }

    fn schedule_restart(&mut self, now: Instant) -> XWaylandRestartDecision {
        self.recent_restarts.push_back(now);
        self.consecutive_failures = self.consecutive_failures.saturating_add(1);
        let attempt = self.consecutive_failures;
        let backoff = self.policy.backoff_for_attempt(attempt);
        let restart_at = now.checked_add(backoff).unwrap_or(now);
        self.status = XWaylandSupervisorStatus::BackoffPending {
            attempt,
            restart_at,
        };
        XWaylandRestartDecision::Scheduled {
            attempt,
            backoff,
            restart_at,
        }
    }

    pub fn respawn_if_due(&mut self) -> Result<(), Failure> {
        let now = self.now();
        if self.real.is_restart_due(now) {
            self.real.note_respawned(now);
            if !self.shutting_down {
                self.ready_at = None;
                self.restart_count = self.restart_count.saturating_add(1);
                self.status = XWaylandSupervisorStatus::Starting;
            }
        }
        self.verify()
    }

    pub fn shutdown(&mut self) -> Result<(), Failure> {
        self.real.shutdown();
        self.shutting_down = true;
        self.ready_at = None;
        self.status = XWaylandSupervisorStatus::Shutdown;
        self.verify()
    }

    fn verify(&self) -> Result<(), Failure> {
        self.verify_core_fields()?;
        self.verify_due_and_wakeup()
    }

    fn verify_core_fields(&self) -> Result<(), Failure> {
        let real = (
            self.real.status(),
            self.real.is_shutting_down(),
            self.real.restart_count(),
        );
        let expected = (self.status, self.shutting_down, self.restart_count);
        if real == expected {
            return Ok(());
        }
        Err(Failure::assert(
            "xwayland-supervisor-state",
            format!("supervisor state diverged: real={real:?}, expected={expected:?}"),
        ))
    }

    fn verify_due_and_wakeup(&self) -> Result<(), Failure> {
        let now = self.now();
        let exp_due = self.expected_restart_due(now);
        if self.real.is_restart_due(now) != exp_due {
            return Err(Failure::assert(
                "xwayland-supervisor-due",
                format!(
                    "is_restart_due={}, expected {exp_due}",
                    self.real.is_restart_due(now)
                ),
            ));
        }
        let exp_wakeup = self.expected_wakeup(now);
        if self.real.next_wakeup(now) != exp_wakeup {
            return Err(Failure::assert(
                "xwayland-supervisor-wakeup",
                format!(
                    "next_wakeup={:?}, expected {exp_wakeup:?}",
                    self.real.next_wakeup(now)
                ),
            ));
        }
        Ok(())
    }

    fn expected_restart_due(&self, now: Instant) -> bool {
        if self.shutting_down {
            return false;
        }
        matches!(
            self.status,
            XWaylandSupervisorStatus::BackoffPending { restart_at, .. } if now >= restart_at
        )
    }

    fn expected_wakeup(&self, now: Instant) -> Option<Duration> {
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
}
