// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

pub const DISPLAY_CONFIRMATION_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmationCountdown {
    Running { deadline: Instant },
    Paused { remaining: Duration },
}

impl ConfirmationCountdown {
    pub(super) fn start(now: Instant, session_active: bool) -> Self {
        if session_active {
            Self::Running {
                deadline: now + DISPLAY_CONFIRMATION_TIMEOUT,
            }
        } else {
            Self::Paused {
                remaining: DISPLAY_CONFIRMATION_TIMEOUT,
            }
        }
    }

    pub(super) fn pause(self, now: Instant) -> Self {
        Self::Paused {
            remaining: self.remaining(now),
        }
    }

    pub(super) fn resume(self, now: Instant) -> Self {
        match self {
            Self::Running { .. } => self,
            Self::Paused { remaining } => Self::Running {
                deadline: now + remaining,
            },
        }
    }

    #[must_use]
    pub fn remaining(self, now: Instant) -> Duration {
        match self {
            Self::Running { deadline } => deadline.saturating_duration_since(now),
            Self::Paused { remaining } => remaining,
        }
    }

    #[must_use]
    pub fn remaining_secs(self, now: Instant) -> u8 {
        let remaining = self.remaining(now);
        let secs = remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0);
        let secs = u8::try_from(secs).unwrap_or(u8::MAX);
        match self {
            Self::Running { .. } => secs,
            // Zero means "cleared" to clients, but a paused countdown has not settled.
            Self::Paused { .. } => secs.max(1),
        }
    }

    #[must_use]
    pub fn has_expired(self, now: Instant) -> bool {
        matches!(self, Self::Running { deadline } if now >= deadline)
    }
}
