// SPDX-License-Identifier: MIT

use super::{IdleClockCore, IdleNotificationId, IdleTimerEntry, IdleTransition};
use std::time::{Duration, Instant};

impl IdleTimerEntry {
    fn is_paused(&self, inhibited: bool) -> bool {
        self.is_idle || (inhibited && self.respect_inhibitors)
    }
}

impl IdleClockCore {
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

    #[must_use]
    pub fn next_deadline(&self, now: Instant) -> Option<Duration> {
        self.next_deadline_filtered(now, |_| true)
    }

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
