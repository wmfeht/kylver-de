// SPDX-License-Identifier: MIT

use super::*;

const POST_BOUNDED_CLEANUP_GRACE: Duration = Duration::from_millis(150);

#[derive(Debug, Default)]
struct InterruptBudgetState {
    started_at: Option<Instant>,
    budget: Duration,
    base_wall_budget: Duration,
    wall_budget: Duration,
    wall_extension_used: bool,
    paused_total: Duration,
    pause_depth: usize,
    paused_since: Option<Instant>,
    timed_out: bool,
    wall_timed_out: bool,
}

impl InterruptBudgetState {
    fn exceeded_reason(&mut self) -> Option<&'static str> {
        let started = self.started_at?;
        if self.timed_out {
            return Some(if self.wall_timed_out { "wall" } else { "cpu" });
        }
        let now = Instant::now();
        let elapsed = now.saturating_duration_since(started);
        if elapsed >= self.wall_budget {
            self.timed_out = true;
            self.wall_timed_out = true;
            return Some("wall");
        }
        let current_pause = self
            .paused_since
            .map_or(Duration::ZERO, |since| now.saturating_duration_since(since));
        let paused = self.paused_total.saturating_add(current_pause);
        if elapsed.saturating_sub(paused) >= self.budget {
            self.timed_out = true;
            return Some("cpu");
        }
        None
    }

    fn begin_host_call(
        &mut self,
        explicit_timeout: Option<Duration>,
    ) -> Result<Duration, Duration> {
        let Some(started) = self.started_at else {
            return Ok(Duration::ZERO);
        };
        if self.wall_timed_out {
            return Err(self.wall_budget);
        }
        let elapsed = started.elapsed();
        let repeated_bounded_over_base = explicit_timeout.is_some()
            && self.wall_extension_used
            && elapsed >= self.base_wall_budget;
        if elapsed >= self.wall_budget || repeated_bounded_over_base {
            self.timed_out = true;
            self.wall_timed_out = true;
            return Err(self.wall_budget);
        }
        Ok(elapsed)
    }

    fn finish_host_call(
        &mut self,
        elapsed_before: Duration,
        explicit_timeout: Option<Duration>,
    ) -> Option<Duration> {
        let started = self.started_at?;
        if self.wall_timed_out {
            return Some(self.wall_budget);
        }
        let elapsed = started.elapsed();
        if elapsed < self.wall_budget {
            return None;
        }
        if let Some(timeout) = explicit_timeout
            && !self.wall_extension_used
            && timeout > self.base_wall_budget
        {
            self.wall_extension_used = true;
            let call_elapsed = elapsed.saturating_sub(elapsed_before);
            let granted = call_elapsed.min(timeout);
            let extended = elapsed_before
                .saturating_add(granted)
                .saturating_add(POST_BOUNDED_CLEANUP_GRACE);
            self.wall_budget = self.wall_budget.max(extended);
            if elapsed < self.wall_budget {
                return None;
            }
        }
        self.timed_out = true;
        self.wall_timed_out = true;
        Some(self.wall_budget)
    }
}

/// Shared CPU-time and wall-clock interrupt budget for a single Luau VM instance.
///
/// Pausing CPU accounting around synchronous `HostBridge` I/O calls (HTTP, subprocesses, sockets,
/// filesystem, D-Bus) excludes short host waits from the 50 ms CPU budget while `wall_budget`
/// guarantees repeated or stalled host calls still abort the turn promptly.
#[derive(Debug, Default)]
pub(crate) struct InterruptBudget {
    state: Mutex<InterruptBudgetState>,
}

impl InterruptBudget {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn begin_turn(&self, budget: Duration, wall_budget: Duration) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let effective_wall = wall_budget.max(budget);
        *s = InterruptBudgetState {
            started_at: Some(Instant::now()),
            budget,
            base_wall_budget: effective_wall,
            wall_budget: effective_wall,
            ..Default::default()
        };
    }

    fn end_turn(&self) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *s = InterruptBudgetState::default();
    }

    /// Pauses CPU budget accounting while a synchronous Rust `HostBridge` call runs.
    /// Supports nesting safely and always resumes via [`HostPauseGuard::drop`].
    pub(crate) fn pause(self: &Arc<Self>) -> HostPauseGuard {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if s.pause_depth == 0 {
            s.paused_since = Some(Instant::now());
        }
        s.pause_depth = s.pause_depth.saturating_add(1);
        HostPauseGuard {
            budget: Arc::clone(self),
        }
    }

    fn resume(&self) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if s.pause_depth > 0 {
            s.pause_depth -= 1;
            if s.pause_depth == 0
                && let Some(since) = s.paused_since.take()
            {
                s.paused_total = s.paused_total.saturating_add(since.elapsed());
            }
        }
    }

    fn exceeded_reason(&self) -> Option<&'static str> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .exceeded_reason()
    }

    pub(crate) fn begin_host_call(
        &self,
        explicit_timeout: Option<Duration>,
    ) -> Result<Duration, Duration> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .begin_host_call(explicit_timeout)
    }

    pub(crate) fn finish_host_call(
        &self,
        elapsed_before: Duration,
        explicit_timeout: Option<Duration>,
    ) -> Option<Duration> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .finish_host_call(elapsed_before, explicit_timeout)
    }

    fn timeout_snapshot(&self) -> (bool, bool) {
        let s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (s.timed_out, s.wall_timed_out)
    }
}

/// RAII guard returned by [`InterruptBudget::pause`] that automatically resumes CPU accounting.
pub(crate) struct HostPauseGuard {
    budget: Arc<InterruptBudget>,
}

impl Drop for HostPauseGuard {
    fn drop(&mut self) {
        self.budget.resume();
    }
}

/// RAII guard that enforces instruction-level CPU-time and wall-clock budgets on a Luau VM.
pub(super) struct InterruptGuard<'a> {
    pub(super) lua: &'a Lua,
    tracker: Arc<InterruptBudget>,
    timed_out: Arc<AtomicBool>,
    budget: Duration,
    wall_budget: Duration,
}

impl<'a> InterruptGuard<'a> {
    pub(super) fn new(
        lua: &'a Lua,
        tracker: &Arc<InterruptBudget>,
        budget: Duration,
        wall_budget: Duration,
    ) -> Self {
        let effective_wall = wall_budget.max(budget);
        tracker.begin_turn(budget, effective_wall);
        let timed_out = Arc::new(AtomicBool::new(false));
        let flag = timed_out.clone();
        let tracker_for_cb = Arc::clone(tracker);
        let budget_ms = budget.as_millis();
        let wall_ms = effective_wall.as_millis();
        lua.set_interrupt(move |_| {
            let Some(kind) = tracker_for_cb.exceeded_reason() else {
                return Ok(VmState::Continue);
            };
            flag.store(true, Ordering::Relaxed);
            let msg = if kind == "wall" {
                format!("Luau execution exceeded wall-clock budget ({wall_ms}ms)")
            } else {
                format!("Luau execution exceeded interrupt budget ({budget_ms}ms)")
            };
            Err(mlua::Error::RuntimeError(msg))
        });
        Self {
            lua,
            tracker: Arc::clone(tracker),
            timed_out,
            budget,
            wall_budget: effective_wall,
        }
    }

    pub(super) fn was_timed_out(&self) -> bool {
        self.timed_out.load(Ordering::Relaxed) || self.tracker.timeout_snapshot().0
    }

    pub(super) fn check_timeout(&self) -> CallResult<()> {
        let (state_timed_out, wall_timed_out) = self.tracker.timeout_snapshot();
        if self.timed_out.load(Ordering::Relaxed) || state_timed_out {
            let msg = if wall_timed_out {
                format!(
                    "Luau execution exceeded wall-clock budget ({}ms)",
                    self.wall_budget.as_millis()
                )
            } else {
                format!(
                    "Luau execution exceeded interrupt budget ({}ms)",
                    self.budget.as_millis()
                )
            };
            Err((true, msg, String::new()))
        } else {
            Ok(())
        }
    }
}

impl Drop for InterruptGuard<'_> {
    fn drop(&mut self) {
        self.lua.remove_interrupt();
        self.tracker.end_turn();
    }
}
