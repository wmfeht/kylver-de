// SPDX-License-Identifier: MIT

use super::*;

#[derive(Debug, Default)]
struct InterruptBudgetState {
    started_at: Option<Instant>,
    budget: Duration,
    paused_total: Duration,
    pause_depth: usize,
    paused_since: Option<Instant>,
}

/// Shared CPU-time interrupt budget for a single Luau VM instance.
///
/// Pausing the budget around synchronous `HostBridge` I/O calls (HTTP, subprocesses, sockets,
/// filesystem, D-Bus) excludes host I/O wait time from Luau's per-turn CPU budget while still
/// aborting pure-Luau infinite loops promptly once the budget elapses.
#[derive(Debug, Default)]
pub(crate) struct InterruptBudget {
    state: Mutex<InterruptBudgetState>,
}

impl InterruptBudget {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn begin_turn(&self, budget: Duration) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *s = InterruptBudgetState {
            started_at: Some(Instant::now()),
            budget,
            ..Default::default()
        };
    }

    fn end_turn(&self) {
        let mut s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.started_at = None;
        s.paused_total = Duration::ZERO;
        s.pause_depth = 0;
        s.paused_since = None;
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

    fn is_exceeded(&self) -> bool {
        let s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(started) = s.started_at else {
            return false;
        };
        let now = Instant::now();
        let elapsed = now.saturating_duration_since(started);
        let current_pause = s
            .paused_since
            .map_or(Duration::ZERO, |since| now.saturating_duration_since(since));
        let paused = s.paused_total.saturating_add(current_pause);
        elapsed.saturating_sub(paused) >= s.budget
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

/// RAII guard that enforces an instruction-level CPU-time interrupt budget on a Luau VM.
pub(super) struct InterruptGuard<'a> {
    pub(super) lua: &'a Lua,
    tracker: Arc<InterruptBudget>,
    timed_out: Arc<AtomicBool>,
    budget: Duration,
}

impl<'a> InterruptGuard<'a> {
    pub(super) fn new(lua: &'a Lua, tracker: &Arc<InterruptBudget>, budget: Duration) -> Self {
        tracker.begin_turn(budget);
        let timed_out = Arc::new(AtomicBool::new(false));
        let flag = timed_out.clone();
        let tracker_for_cb = Arc::clone(tracker);
        let budget_ms = budget.as_millis();
        lua.set_interrupt(move |_| {
            if tracker_for_cb.is_exceeded() {
                flag.store(true, Ordering::Relaxed);
                Err(mlua::Error::RuntimeError(format!(
                    "Luau execution exceeded interrupt budget ({budget_ms}ms)"
                )))
            } else {
                Ok(VmState::Continue)
            }
        });
        Self {
            lua,
            tracker: Arc::clone(tracker),
            timed_out,
            budget,
        }
    }

    pub(super) fn was_timed_out(&self) -> bool {
        self.timed_out.load(Ordering::Relaxed)
    }

    pub(super) fn check_timeout(&self) -> CallResult<()> {
        if self.was_timed_out() {
            Err((
                true,
                format!(
                    "Luau execution exceeded interrupt budget ({}ms)",
                    self.budget.as_millis()
                ),
                String::new(),
            ))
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
