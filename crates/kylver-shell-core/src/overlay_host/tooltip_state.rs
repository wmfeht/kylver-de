// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use super::{BarEdge, LogicalRect, normalize_tooltip_text};

pub const TOOLTIP_INITIAL_DELAY: Duration = Duration::from_millis(400);
pub const TOOLTIP_WARM_WINDOW: Duration = Duration::from_millis(400);
pub const TOOLTIP_WATCHDOG_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, PartialEq)]
pub struct TooltipRequest {
    pub owner_id: String,
    pub text: String,
    pub anchor_rect: LogicalRect,
    pub bar_edge: BarEdge,
    pub is_panel: bool,
    pub monitor_size: (f32, f32),
    pub monitor_global_id: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TooltipPhase {
    Idle,
    Pending {
        request: TooltipRequest,
        show_at: Instant,
        last_seen: Instant,
    },
    Visible {
        request: TooltipRequest,
        shown_at: Instant,
        last_seen: Instant,
    },
    Cooldown {
        warm_until: Instant,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum TooltipCommand {
    Noop,
    ScheduleTick(Instant),
    Show(TooltipRequest),
    Hide,
}

#[derive(Clone, Debug)]
pub struct TooltipStateMachine {
    phase: TooltipPhase,
    initial_delay: Duration,
    warm_window: Duration,
    watchdog_timeout: Duration,
}

impl Default for TooltipStateMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl TooltipStateMachine {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            phase: TooltipPhase::Idle,
            initial_delay: TOOLTIP_INITIAL_DELAY,
            warm_window: TOOLTIP_WARM_WINDOW,
            watchdog_timeout: TOOLTIP_WATCHDOG_INTERVAL,
        }
    }

    #[must_use]
    pub const fn phase(&self) -> &TooltipPhase {
        &self.phase
    }

    #[must_use]
    pub fn visible_request(&self) -> Option<&TooltipRequest> {
        match &self.phase {
            TooltipPhase::Visible { request, .. } => Some(request),
            _ => None,
        }
    }

    #[must_use]
    pub const fn is_visible(&self) -> bool {
        matches!(self.phase, TooltipPhase::Visible { .. })
    }

    #[must_use]
    pub fn is_warm(&self, now: Instant) -> bool {
        match &self.phase {
            TooltipPhase::Visible { .. } => true,
            TooltipPhase::Cooldown { warm_until } => now < *warm_until,
            TooltipPhase::Idle | TooltipPhase::Pending { .. } => false,
        }
    }

    pub fn on_hover_enter(&mut self, mut request: TooltipRequest, now: Instant) -> TooltipCommand {
        let normalized = normalize_tooltip_text(&request.text);
        if normalized.is_empty() {
            return self.dismiss(now, false);
        }
        request.text = normalized;

        if self.is_warm(now) {
            self.phase = TooltipPhase::Visible {
                request: request.clone(),
                shown_at: now,
                last_seen: now,
            };
            return TooltipCommand::Show(request);
        }

        let show_at = now + self.initial_delay;
        self.phase = TooltipPhase::Pending {
            request,
            show_at,
            last_seen: now,
        };
        TooltipCommand::ScheduleTick(show_at)
    }

    pub fn on_hover_heartbeat(&mut self, owner_id: &str, now: Instant) {
        match &mut self.phase {
            TooltipPhase::Pending {
                request, last_seen, ..
            }
            | TooltipPhase::Visible {
                request, last_seen, ..
            } if request.owner_id == owner_id => {
                *last_seen = now;
            }
            _ => {}
        }
    }

    pub fn on_hover_leave(&mut self, owner_id: &str, now: Instant) -> TooltipCommand {
        match &self.phase {
            TooltipPhase::Visible { request, .. } if request.owner_id == owner_id => {
                self.phase = TooltipPhase::Cooldown {
                    warm_until: now + self.warm_window,
                };
                TooltipCommand::Hide
            }
            TooltipPhase::Pending { request, .. } if request.owner_id == owner_id => {
                self.phase = TooltipPhase::Idle;
                TooltipCommand::Noop
            }
            _ => TooltipCommand::Noop,
        }
    }

    pub fn sync_owner_texts(
        &mut self,
        updates: &[(String, String)],
        now: Instant,
    ) -> (bool, TooltipCommand) {
        self.sync_active_text(|_| true, updates, now)
    }

    pub(super) fn sync_active_text(
        &mut self,
        matches_surface: impl FnOnce(&TooltipRequest) -> bool,
        updates: &[(String, String)],
        now: Instant,
    ) -> (bool, TooltipCommand) {
        let next_text = match &self.phase {
            TooltipPhase::Pending { request, .. } | TooltipPhase::Visible { request, .. } => {
                if !matches_surface(request) {
                    return (false, TooltipCommand::Noop);
                }
                let Some((_, raw)) = updates.iter().find(|(id, _)| id == &request.owner_id) else {
                    return (false, TooltipCommand::Noop);
                };
                let next_normalized = normalize_tooltip_text(raw);
                if next_normalized == normalize_tooltip_text(&request.text) {
                    return (false, TooltipCommand::Noop);
                }
                next_normalized
            }
            TooltipPhase::Idle | TooltipPhase::Cooldown { .. } => {
                return (false, TooltipCommand::Noop);
            }
        };

        if next_text.is_empty() {
            return (true, self.dismiss(now, false));
        }

        match &mut self.phase {
            TooltipPhase::Pending { request, .. } => {
                request.text = next_text;
                (true, TooltipCommand::Noop)
            }
            TooltipPhase::Visible { request, .. } => {
                request.text = next_text;
                (true, TooltipCommand::Show(request.clone()))
            }
            TooltipPhase::Idle | TooltipPhase::Cooldown { .. } => (false, TooltipCommand::Noop),
        }
    }

    pub fn dismiss(&mut self, now: Instant, preserve_warm: bool) -> TooltipCommand {
        let was_visible = self.is_visible();
        self.phase = if was_visible && preserve_warm {
            TooltipPhase::Cooldown {
                warm_until: now + self.warm_window,
            }
        } else {
            TooltipPhase::Idle
        };
        if was_visible {
            TooltipCommand::Hide
        } else {
            TooltipCommand::Noop
        }
    }

    pub fn tick(&mut self, now: Instant) -> TooltipCommand {
        match &self.phase {
            TooltipPhase::Pending {
                request, show_at, ..
            } if now >= *show_at => {
                let req = request.clone();
                self.phase = TooltipPhase::Visible {
                    request: req.clone(),
                    shown_at: now,
                    last_seen: now,
                };
                TooltipCommand::Show(req)
            }
            TooltipPhase::Cooldown { warm_until } if now >= *warm_until => {
                self.phase = TooltipPhase::Idle;
                TooltipCommand::Noop
            }
            _ => TooltipCommand::Noop,
        }
    }

    pub fn watchdog_tick(&mut self, now: Instant, hover_alive: bool) -> TooltipCommand {
        match &self.phase {
            TooltipPhase::Visible { last_seen, .. } => {
                let stale = now.saturating_duration_since(*last_seen) >= self.watchdog_timeout;
                if !hover_alive || stale {
                    self.phase = TooltipPhase::Cooldown {
                        warm_until: now + self.warm_window,
                    };
                    TooltipCommand::Hide
                } else {
                    TooltipCommand::Noop
                }
            }
            TooltipPhase::Pending { .. } if !hover_alive => {
                self.phase = TooltipPhase::Idle;
                TooltipCommand::Noop
            }
            TooltipPhase::Cooldown { warm_until } if now >= *warm_until => {
                self.phase = TooltipPhase::Idle;
                TooltipCommand::Noop
            }
            _ => TooltipCommand::Noop,
        }
    }

    #[must_use]
    pub fn next_deadline(&self) -> Option<Instant> {
        match &self.phase {
            TooltipPhase::Idle => None,
            TooltipPhase::Pending { show_at, .. } => Some(*show_at),
            TooltipPhase::Visible { last_seen, .. } => Some(*last_seen + self.watchdog_timeout),
            TooltipPhase::Cooldown { warm_until } => Some(*warm_until),
        }
    }
}

impl TooltipRequest {
    pub(super) fn matches_surface(&self, monitor: Option<u32>, is_panel: bool) -> bool {
        self.is_panel == is_panel
            && monitor
                .zip(self.monitor_global_id)
                .is_none_or(|(surface, owner)| surface == owner)
    }
}
