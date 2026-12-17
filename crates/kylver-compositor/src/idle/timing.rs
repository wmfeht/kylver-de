// SPDX-License-Identifier: MIT

//! Virtual-clock transitions and deadline selection.
use super::{IdleClockCore, IdleNotificationId, IdleTimerEntry, IdleTransition};
use std::time::{Duration, Instant};

impl IdleTimerEntry {
    fn is_paused(&self, inhibited: bool) -> bool {
        self.is_idle || (inhibited && self.respect_inhibitors)
    }
}

impl IdleClockCore {
    /// Records user input activity at `now`: resets `last_activity` on every notification and
    /// transitions any currently idled notification back to active (`IdleTransition::Resumed`).
    #[must_use]
    pub fn notify_activity(&mut self, now: Instant) -> Vec<IdleTransition> {
        let mut transitions = Vec::new();
        for (&id, entry) in &mut self.entries {
            entry.last_activity = now;
            if entry.is_idle {
                entry.is_idle = false;
                transitions.push(IdleTransition::Resumed(id));
            }
        }
        transitions
    }

    /// Updates effective idle inhibition state at `now`.
    ///
    /// - Transition `false -> true`: wakes any idled notification with `respect_inhibitors == true`
    ///   (`IdleTransition::Resumed`).
    /// - Transition `true -> false`: resets `last_activity = now` on all notifications with
    ///   `respect_inhibitors == true` so they measure a full idle timeout after inhibition ends
    ///   instead of firing immediately.
    /// - Unchanged state: no-op.
    #[must_use]
    pub fn set_inhibited(&mut self, inhibited: bool, now: Instant) -> Vec<IdleTransition> {
        if self.inhibited == inhibited {
            return Vec::new();
        }
        self.inhibited = inhibited;
        let mut transitions = Vec::new();
        for (&id, entry) in &mut self.entries {
            if !entry.respect_inhibitors {
                continue;
            }
            if !inhibited {
                entry.last_activity = now;
            } else if entry.is_idle {
                entry.is_idle = false;
                transitions.push(IdleTransition::Resumed(id));
            }
        }
        transitions
    }

    /// Advances idle timers to `now`, returning all [`IdleTransition::Idled`] events that fired
    /// along with the shortest remaining [`Duration`] until the next pending deadline (or `None`
    /// if no non-idled, uninhibited timers remain).
    #[must_use]
    pub fn poll(&mut self, now: Instant) -> (Vec<IdleTransition>, Option<Duration>) {
        let mut transitions = Vec::new();
        let mut shortest: Option<Duration> = None;

        for (&id, entry) in &mut self.entries {
            if entry.is_paused(self.inhibited) {
                continue;
            }
            let Some(deadline) = entry.last_activity.checked_add(entry.timeout) else {
                continue;
            };
            if now >= deadline {
                entry.is_idle = true;
                transitions.push(IdleTransition::Idled(id));
            } else {
                let remaining = deadline.saturating_duration_since(now);
                shortest = Some(match shortest {
                    Some(current) => current.min(remaining),
                    None => remaining,
                });
            }
        }

        (transitions, shortest)
    }

    /// Computes the shortest remaining [`Duration`] until the next active deadline at `now`
    /// across all tracked timers, without mutating state.
    #[must_use]
    pub fn next_deadline(&self, now: Instant) -> Option<Duration> {
        self.next_deadline_filtered(now, |_| true)
    }

    /// Computes the shortest remaining [`Duration`] until the next active deadline at `now`,
    /// considering only timers for which `is_live(id)` returns `true`.
    #[must_use]
    pub fn next_deadline_filtered(
        &self,
        now: Instant,
        mut is_live: impl FnMut(IdleNotificationId) -> bool,
    ) -> Option<Duration> {
        let mut shortest: Option<Duration> = None;
        for (&id, entry) in &self.entries {
            if entry.is_paused(self.inhibited) || !is_live(id) {
                continue;
            }
            let Some(deadline) = entry.last_activity.checked_add(entry.timeout) else {
                continue;
            };
            let remaining = deadline.saturating_duration_since(now);
            shortest = Some(match shortest {
                Some(current) => current.min(remaining),
                None => remaining,
            });
        }
        shortest
    }
}
