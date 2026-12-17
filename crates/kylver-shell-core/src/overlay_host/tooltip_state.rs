// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use super::{BarEdge, LogicalRect, normalize_tooltip_text};

/// Initial hover delay before a bar tooltip opens (400 ms).
pub const TOOLTIP_INITIAL_DELAY: Duration = Duration::from_millis(400);
/// Warm-handoff window after a tooltip hides during which hovering a neighbor opens immediately.
pub const TOOLTIP_WARM_WINDOW: Duration = Duration::from_millis(400);
/// Watchdog interval for detecting stale hover state on bar tooltips (100 ms).
pub const TOOLTIP_WATCHDOG_INTERVAL: Duration = Duration::from_millis(100);

/// Tooltip display request captured from a widget's hover and `El::on_layout` rectangle.
#[derive(Clone, Debug, PartialEq)]
pub struct TooltipRequest {
    /// Widget or extension identifier that owns this tooltip.
    pub owner_id: String,
    /// Tooltip label text.
    pub text: String,
    /// Output-local anchor rectangle of the hovered widget.
    pub anchor_rect: LogicalRect,
    /// Edge where the host bar is attached.
    pub bar_edge: BarEdge,
    /// When `true`, `anchor_rect` belongs to a panel control (placed below, flipping above near
    /// the bottom edge) rather than the bar strip.
    pub is_panel: bool,
    /// Logical `(width, height)` of the host output.
    pub monitor_size: (f32, f32),
    /// Optional Wayland `wl_output` global name.
    pub monitor_global_id: Option<u32>,
}

/// Lifecycle phase of [`TooltipStateMachine`].
#[derive(Clone, Debug, PartialEq)]
pub enum TooltipPhase {
    /// No tooltip pending or visible.
    Idle,
    /// Waiting out [`TOOLTIP_INITIAL_DELAY`] before revealing `request`.
    Pending {
        /// Request waiting to be revealed.
        request: TooltipRequest,
        /// Timestamp when the tooltip becomes visible.
        show_at: Instant,
        /// Last hover heartbeat timestamp.
        last_seen: Instant,
    },
    /// Tooltip is currently shown.
    Visible {
        /// Currently visible request.
        request: TooltipRequest,
        /// Timestamp when the tooltip was revealed.
        shown_at: Instant,
        /// Last hover heartbeat timestamp.
        last_seen: Instant,
    },
    /// Recently hidden tooltip within the warm-handoff window.
    Cooldown {
        /// Timestamp when warm handoff expires back to [`Self::Idle`].
        warm_until: Instant,
    },
}

/// Side-effect instruction returned by [`TooltipStateMachine`] transitions.
#[derive(Clone, Debug, PartialEq)]
pub enum TooltipCommand {
    /// No panel update required.
    Noop,
    /// Schedule a timer tick at the given [`Instant`].
    ScheduleTick(Instant),
    /// Reveal or update the floating tooltip panel for this request.
    Show(TooltipRequest),
    /// Hide the floating tooltip panel.
    Hide,
}

/// Pure, deterministic state machine implementing bar tooltip timing:
/// - **400 ms** initial hover delay
/// - **400 ms** warm-handoff window (hovering a neighbor opens at **0 ms**)
/// - **100 ms** stale-hover watchdog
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
    /// Creates a new [`TooltipStateMachine`] with default desktop timings.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            phase: TooltipPhase::Idle,
            initial_delay: TOOLTIP_INITIAL_DELAY,
            warm_window: TOOLTIP_WARM_WINDOW,
            watchdog_timeout: TOOLTIP_WATCHDOG_INTERVAL,
        }
    }

    /// Returns the current [`TooltipPhase`].
    #[must_use]
    pub const fn phase(&self) -> &TooltipPhase {
        &self.phase
    }

    /// Returns the currently visible tooltip request, if any.
    #[must_use]
    pub fn visible_request(&self) -> Option<&TooltipRequest> {
        match &self.phase {
            TooltipPhase::Visible { request, .. } => Some(request),
            _ => None,
        }
    }

    /// Returns `true` when the tooltip is actively visible.
    #[must_use]
    pub const fn is_visible(&self) -> bool {
        matches!(self.phase, TooltipPhase::Visible { .. })
    }

    /// Returns `true` when within the warm-handoff window (visible or inside post-hide cooldown).
    #[must_use]
    pub fn is_warm(&self, now: Instant) -> bool {
        match &self.phase {
            TooltipPhase::Visible { .. } => true,
            TooltipPhase::Cooldown { warm_until } => now < *warm_until,
            TooltipPhase::Idle | TooltipPhase::Pending { .. } => false,
        }
    }

    /// Handles pointer hover entering a widget.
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

    /// Refreshes hover liveness for `owner_id` so the 100 ms watchdog keeps the tooltip open.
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

    /// Handles pointer leaving `owner_id`, starting warm-handoff cooldown if visible.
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

    /// Synchronizes an active pending or visible tooltip's text against freshly rendered
    /// `(owner_id, tooltip_text)` updates.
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

    /// Immediately dismisses any pending or visible tooltip.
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

    /// Advances scheduled reveal and cooldown timers to `now`.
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

    /// Runs the 100 ms stale-hover watchdog check.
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

    /// Returns the next deadline at which [`Self::tick`] or [`Self::watchdog_tick`] should run.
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
