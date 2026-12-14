//! Anchored popup coordination, bar widget anchor tracking, and floating tooltip timing state
//! machine for `kylver_shell_v1` panels.
//!
//! All coordinates are expressed in output-local logical points so anchored cards, keyboard
//! panels, and tooltips map directly onto `kylver_shell_panel_v1.set_geometry`.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use kylver_tokens::SemanticTokens;
use rune::text::RichLayoutOptions;
use rune::{Family, TextStyle};
use serde::{Deserialize, Serialize};

use crate::surface::{
    BarEdge, DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH, KeyboardMode, OutputInfo,
};

/// Initial hover delay before a bar tooltip opens (400 ms).
pub const TOOLTIP_INITIAL_DELAY: Duration = Duration::from_millis(400);
/// Warm-handoff window after a tooltip hides during which hovering a neighbor opens immediately.
pub const TOOLTIP_WARM_WINDOW: Duration = Duration::from_millis(400);
/// Watchdog interval for detecting stale hover state on bar tooltips (100 ms).
pub const TOOLTIP_WATCHDOG_INTERVAL: Duration = Duration::from_millis(100);
/// Gap between a hovered bar element's rect and the floating tooltip panel.
pub const TOOLTIP_OFFSET_PX: f32 = 6.0;
/// Horizontal padding inside a floating tooltip bubble.
pub const TOOLTIP_PAD_X: f32 = 10.0;
/// Vertical padding inside a floating tooltip bubble.
pub const TOOLTIP_PAD_Y: f32 = 7.0;
/// Default border width for floating tooltips.
pub const TOOLTIP_BORDER_WIDTH: f32 = 1.0;
/// Base font size in points for floating tooltip labels at `font_scale == 1.0`.
pub const TOOLTIP_FONT_SIZE: f32 = 11.0;
/// Base line height in points for floating tooltip labels at `font_scale == 1.0`.
pub const TOOLTIP_LINE_HEIGHT: f32 = 14.0;
/// Minimum outer width in logical points for a floating tooltip bubble.
pub const TOOLTIP_MIN_WIDTH: f32 = 36.0;
/// Maximum outer width in logical points for a floating tooltip bubble at `font_scale == 1.0`.
pub const TOOLTIP_MAX_WIDTH: f32 = 360.0;
/// Minimum outer height in logical points for a floating tooltip bubble.
pub const TOOLTIP_MIN_HEIGHT: f32 = 22.0;
/// Maximum outer height in logical points for a floating tooltip bubble at `font_scale == 1.0`.
pub const TOOLTIP_MAX_HEIGHT: f32 = 240.0;
/// Horizontal slack in logical points added around shaped text width so fractional HiDPI scales
/// never trigger an unexpected extra line wrap inside `TooltipSurface`.
const TOOLTIP_WRAP_SLACK_PX: f32 = 2.0;
/// Upper bound on distinct custom font-family names interned for `Family::Named`.
const MAX_INTERNED_TOOLTIP_FONT_FAMILIES: usize = 64;
/// Default UI sans family pinned on tooltip text styles so `measure_with` and `TooltipSurface`
/// never diverge when thread-local `Family::Sans` changes.
const DEFAULT_TOOLTIP_FONT_FAMILY: &str = "Inter";

/// Duration for which a newly opened [`KeyboardPanelSpec`] primes keyboard focus with
/// [`KeyboardMode::Exclusive`] before relaxing to [`KeyboardMode::OnDemand`].
pub const FOCUS_PRIME_DURATION: Duration = Duration::from_millis(75);

/// Logical rectangle `[x, y, width, height]` in output-local Wayland points.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LogicalRect {
    /// Horizontal offset from the output's left edge in logical points.
    pub x: f32,
    /// Vertical offset from the output's top edge in logical points.
    pub y: f32,
    /// Width in logical points.
    pub width: f32,
    /// Height in logical points.
    pub height: f32,
}

impl LogicalRect {
    /// Constructs a [`LogicalRect`] from an `El::on_layout` `[x, y, w, h]` array.
    #[must_use]
    pub const fn from_array(rect: [f32; 4]) -> Self {
        Self {
            x: rect[0],
            y: rect[1],
            width: rect[2],
            height: rect[3],
        }
    }

    /// Converts this rectangle to `[x, y, width, height]`.
    #[must_use]
    pub const fn to_array(self) -> [f32; 4] {
        [self.x, self.y, self.width, self.height]
    }

    /// Returns `true` if point `(px, py)` lies inside this rectangle (inclusive of start edges).
    #[must_use]
    pub fn contains(self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.x + self.width && py >= self.y && py < self.y + self.height
    }

    /// Converts this rectangle to integer `(x, y, width, height)` suitable for
    /// `kylver_shell_panel_v1.set_geometry`.
    #[must_use]
    pub fn to_protocol_geometry(self) -> (i32, i32, u32, u32) {
        let x = if self.x.is_finite() {
            self.x.round() as i32
        } else {
            0
        };
        let y = if self.y.is_finite() {
            self.y.round() as i32
        } else {
            0
        };
        let w = if self.width.is_finite() && self.width >= 1.0 {
            self.width.round() as u32
        } else {
            1
        };
        let h = if self.height.is_finite() && self.height >= 1.0 {
            self.height.round() as u32
        } else {
            1
        };
        (x, y, w, h)
    }

    /// Converts this rectangle into an integer `(x, y, width, height)` box suitable for
    /// `wl_region.add`, rounding outward (`floor` on origin, `ceil` on far edges) so fractional
    /// layout coordinates never clip interactive borders. Returns `None` for non-finite or empty
    /// rectangles.
    #[must_use]
    pub fn to_protocol_input_rect(self) -> Option<(i32, i32, i32, i32)> {
        if !self.x.is_finite()
            || !self.y.is_finite()
            || !self.width.is_finite()
            || !self.height.is_finite()
            || self.width <= 0.0
            || self.height <= 0.0
        {
            return None;
        }
        let x0 = self.x.floor() as i32;
        let y0 = self.y.floor() as i32;
        let x1 = (self.x + self.width).ceil() as i32;
        let y1 = (self.y + self.height).ceil() as i32;
        let width = x1.saturating_sub(x0);
        let height = y1.saturating_sub(y0);
        if width > 0 && height > 0 {
            Some((x0, y0, width, height))
        } else {
            None
        }
    }
}

/// Outward shadow/glow bleed padding (in logical pixels) around a bar strip.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BarBleedInsets {
    /// Bleed facing inward toward the desktop workspace.
    pub inward: f32,
    /// Bleed facing outward toward the screen edge.
    pub outer: f32,
    /// Symmetric bleed along both ends of the bar's main axis.
    pub side: f32,
}

/// Computes `(inward, outer, side)` shadow/glow bleed padding for a bar on `edge`.
#[must_use]
pub fn compute_bar_bleed_insets(
    edge: BarEdge,
    monitor_size: (f32, f32),
    floating_margins: Option<(f32, f32)>,
    shadow_bleed: f32,
) -> BarBleedInsets {
    let bleed = if shadow_bleed.is_finite() {
        shadow_bleed.max(0.0)
    } else {
        0.0
    };
    if bleed <= 0.0 {
        return BarBleedInsets::default();
    }
    let Some((fx_raw, fy_raw)) = floating_margins else {
        return BarBleedInsets {
            inward: bleed,
            outer: 0.0,
            side: 0.0,
        };
    };
    let fx = if fx_raw.is_finite() {
        fx_raw.max(0.0)
    } else {
        0.0
    };
    let fy = if fy_raw.is_finite() {
        fy_raw.max(0.0)
    } else {
        0.0
    };
    let mon_w = if monitor_size.0.is_finite() && monitor_size.0 >= 320.0 {
        monitor_size.0
    } else {
        DEFAULT_OUTPUT_WIDTH
    };
    let mon_h = if monitor_size.1.is_finite() && monitor_size.1 >= 240.0 {
        monitor_size.1
    } else {
        DEFAULT_OUTPUT_HEIGHT
    };

    match edge {
        BarEdge::Top | BarEdge::Bottom => {
            let bar_w = (mon_w - 2.0 * fx).max(320.0).min(mon_w);
            let avail_side = ((mon_w - bar_w) * 0.5).max(0.0);
            BarBleedInsets {
                inward: bleed,
                outer: bleed.min(fy),
                side: bleed.min(avail_side),
            }
        }
        BarEdge::Left | BarEdge::Right => {
            let bar_h = (mon_h - 2.0 * fy).max(240.0).min(mon_h);
            let avail_side = ((mon_h - bar_h) * 0.5).max(0.0);
            BarBleedInsets {
                inward: bleed,
                outer: bleed.min(fx),
                side: bleed.min(avail_side),
            }
        }
    }
}

/// Expands a bar's visible output-local [`LogicalRect`] (`base_rect`) to include transparent
/// shadow/glow bleed margins (`insets`) clamped within `output_size`.
#[must_use]
pub fn expand_bar_rect_with_bleed(
    edge: BarEdge,
    base_rect: LogicalRect,
    output_size: (f32, f32),
    insets: BarBleedInsets,
) -> LogicalRect {
    let inward = if insets.inward.is_finite() {
        insets.inward.max(0.0)
    } else {
        0.0
    };
    let outer = if insets.outer.is_finite() {
        insets.outer.max(0.0)
    } else {
        0.0
    };
    let side = if insets.side.is_finite() {
        insets.side.max(0.0)
    } else {
        0.0
    };
    if inward <= 0.0 && outer <= 0.0 && side <= 0.0 {
        return base_rect;
    }

    let mon_w = if output_size.0.is_finite() && output_size.0 >= 1.0 {
        output_size.0
    } else {
        DEFAULT_OUTPUT_WIDTH
    };
    let mon_h = if output_size.1.is_finite() && output_size.1 >= 1.0 {
        output_size.1
    } else {
        DEFAULT_OUTPUT_HEIGHT
    };

    match edge {
        BarEdge::Top => {
            let x = (base_rect.x - side).max(0.0);
            let y = (base_rect.y - outer).max(0.0);
            let width = (base_rect.width + 2.0 * side).min((mon_w - x).max(1.0));
            let height = (base_rect.height + outer + inward).min((mon_h - y).max(1.0));
            LogicalRect {
                x,
                y,
                width,
                height,
            }
        }
        BarEdge::Bottom => {
            let x = (base_rect.x - side).max(0.0);
            let y = (base_rect.y - inward).max(0.0);
            let width = (base_rect.width + 2.0 * side).min((mon_w - x).max(1.0));
            let height = (base_rect.height + outer + inward).min((mon_h - y).max(1.0));
            LogicalRect {
                x,
                y,
                width,
                height,
            }
        }
        BarEdge::Left => {
            let x = (base_rect.x - outer).max(0.0);
            let y = (base_rect.y - side).max(0.0);
            let width = (base_rect.width + outer + inward).min((mon_w - x).max(1.0));
            let height = (base_rect.height + 2.0 * side).min((mon_h - y).max(1.0));
            LogicalRect {
                x,
                y,
                width,
                height,
            }
        }
        BarEdge::Right => {
            let x = (base_rect.x - inward).max(0.0);
            let y = (base_rect.y - side).max(0.0);
            let width = (base_rect.width + outer + inward).min((mon_w - x).max(1.0));
            let height = (base_rect.height + 2.0 * side).min((mon_h - y).max(1.0));
            LogicalRect {
                x,
                y,
                width,
                height,
            }
        }
    }
}

/// Computes the surface-local [`LogicalRect`] of the visible bar chrome inside a surface expanded
/// via [`expand_bar_rect_with_bleed`] so `wl_surface.set_input_region` restricts pointer input
/// strictly to the bar pill while transparent shadow/glow bleed remains click-through.
#[must_use]
pub fn bar_chrome_local_rect(
    edge: BarEdge,
    base_rect: LogicalRect,
    output_size: (f32, f32),
    insets: BarBleedInsets,
) -> LogicalRect {
    let expanded = expand_bar_rect_with_bleed(edge, base_rect, output_size, insets);
    LogicalRect {
        x: (base_rect.x - expanded.x).max(0.0),
        y: (base_rect.y - expanded.y).max(0.0),
        width: base_rect.width.max(1.0),
        height: base_rect.height.max(1.0),
    }
}

// ============================================================================
// Floating Tooltip State Machine & Coordinator
// ============================================================================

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
        self.sync_active_text(
            None,
            None,
            |active_owner| {
                updates
                    .iter()
                    .find(|(id, _)| id == active_owner)
                    .map(|(_, text)| text.as_str())
            },
            now,
        )
    }

    fn sync_active_text<'a>(
        &mut self,
        monitor_global_id: Option<u32>,
        is_panel: Option<bool>,
        lookup: impl FnOnce(&str) -> Option<&'a str>,
        now: Instant,
    ) -> (bool, TooltipCommand) {
        let next_text = match &self.phase {
            TooltipPhase::Pending { request, .. } | TooltipPhase::Visible { request, .. } => {
                if !tooltip_request_matches_filter(request, monitor_global_id, is_panel) {
                    return (false, TooltipCommand::Noop);
                }
                let Some(raw) = lookup(&request.owner_id) else {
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

/// Maximum finite coordinate/dimension accepted by tooltip geometry math so additions and
/// subtractions can never overflow to `f32::INFINITY` or `NaN`.
const MAX_SAFE_TOOLTIP_COORD: f32 = 1_000_000.0;

fn sanitize_tooltip_bounds(
    anchor_rect: LogicalRect,
    tooltip_size: (f32, f32),
    monitor_size: (f32, f32),
    offset: f32,
) -> (LogicalRect, f32, f32, f32, f32, f32, f32, f32) {
    let tw = if tooltip_size.0.is_finite() {
        tooltip_size.0.clamp(24.0, MAX_SAFE_TOOLTIP_COORD)
    } else {
        24.0
    };
    let th = if tooltip_size.1.is_finite() {
        tooltip_size.1.clamp(20.0, MAX_SAFE_TOOLTIP_COORD)
    } else {
        20.0
    };
    let safe_offset = if offset.is_finite() {
        offset.clamp(0.0, MAX_SAFE_TOOLTIP_COORD)
    } else {
        TOOLTIP_OFFSET_PX
    };
    let mon_w = if monitor_size.0.is_finite() && monitor_size.0 > 0.0 {
        monitor_size.0.min(MAX_SAFE_TOOLTIP_COORD)
    } else {
        DEFAULT_OUTPUT_WIDTH
    };
    let mon_h = if monitor_size.1.is_finite() && monitor_size.1 > 0.0 {
        monitor_size.1.min(MAX_SAFE_TOOLTIP_COORD)
    } else {
        DEFAULT_OUTPUT_HEIGHT
    };
    let edge_pad = TOOLTIP_OFFSET_PX;
    let max_x = (mon_w - tw - edge_pad).max(edge_pad);
    let max_y = (mon_h - th - edge_pad).max(edge_pad);
    let safe_anchor = LogicalRect {
        x: if anchor_rect.x.is_finite() {
            anchor_rect
                .x
                .clamp(-MAX_SAFE_TOOLTIP_COORD, MAX_SAFE_TOOLTIP_COORD)
        } else {
            0.0
        },
        y: if anchor_rect.y.is_finite() {
            anchor_rect
                .y
                .clamp(-MAX_SAFE_TOOLTIP_COORD, MAX_SAFE_TOOLTIP_COORD)
        } else {
            0.0
        },
        width: if anchor_rect.width.is_finite() {
            anchor_rect.width.clamp(0.0, MAX_SAFE_TOOLTIP_COORD)
        } else {
            0.0
        },
        height: if anchor_rect.height.is_finite() {
            anchor_rect.height.clamp(0.0, MAX_SAFE_TOOLTIP_COORD)
        } else {
            0.0
        },
    };
    (safe_anchor, tw, th, mon_w, mon_h, safe_offset, max_x, max_y)
}

#[inline]
fn clamp_finite_coord(raw: f32, edge_pad: f32, max_bound: f32) -> f32 {
    if raw.is_finite() {
        raw.round().clamp(edge_pad, max_bound)
    } else {
        edge_pad
    }
}

/// Computes the clamped floating tooltip rectangle `offset` px off `anchor_rect`.
#[must_use]
pub fn compute_tooltip_rect(
    anchor_rect: LogicalRect,
    tooltip_size: (f32, f32),
    bar_edge: BarEdge,
    monitor_size: (f32, f32),
    offset: f32,
) -> LogicalRect {
    let (anchor, tw, th, _mon_w, _mon_h, safe_offset, max_x, max_y) =
        sanitize_tooltip_bounds(anchor_rect, tooltip_size, monitor_size, offset);
    let edge_pad = TOOLTIP_OFFSET_PX;

    let (raw_x, raw_y) = match bar_edge {
        BarEdge::Top => (
            anchor.x + anchor.width * 0.5 - tw * 0.5,
            anchor.y + anchor.height + safe_offset,
        ),
        BarEdge::Bottom => (
            anchor.x + anchor.width * 0.5 - tw * 0.5,
            anchor.y - safe_offset - th,
        ),
        BarEdge::Left => (
            anchor.x + anchor.width + safe_offset,
            anchor.y + anchor.height * 0.5 - th * 0.5,
        ),
        BarEdge::Right => (
            anchor.x - safe_offset - tw,
            anchor.y + anchor.height * 0.5 - th * 0.5,
        ),
    };

    LogicalRect {
        x: clamp_finite_coord(raw_x, edge_pad, max_x),
        y: clamp_finite_coord(raw_y, edge_pad, max_y),
        width: tw,
        height: th,
    }
}

/// Computes the clamped floating tooltip rectangle for a panel control (below by default, flipping
/// above near the bottom edge of `monitor_size`).
#[must_use]
pub fn compute_panel_tooltip_rect(
    anchor_rect: LogicalRect,
    tooltip_size: (f32, f32),
    monitor_size: (f32, f32),
    offset: f32,
) -> LogicalRect {
    let (anchor, tw, th, _mon_w, mon_h, safe_offset, max_x, max_y) =
        sanitize_tooltip_bounds(anchor_rect, tooltip_size, monitor_size, offset);
    let edge_pad = TOOLTIP_OFFSET_PX;

    let raw_x = anchor.x + anchor.width * 0.5 - tw * 0.5;
    let below_y = anchor.y + anchor.height + safe_offset;
    let raw_y = if below_y + th <= mon_h - edge_pad {
        below_y
    } else {
        anchor.y - safe_offset - th
    };

    LogicalRect {
        x: clamp_finite_coord(raw_x, edge_pad, max_x),
        y: clamp_finite_coord(raw_y, edge_pad, max_y),
        width: tw,
        height: th,
    }
}

/// Computes the output-local tooltip rectangle for a [`TooltipRequest`].
#[must_use]
pub fn compute_request_tooltip_rect(
    req: &TooltipRequest,
    tooltip_size: (f32, f32),
    offset: f32,
) -> LogicalRect {
    if req.is_panel {
        compute_panel_tooltip_rect(req.anchor_rect, tooltip_size, req.monitor_size, offset)
    } else {
        compute_tooltip_rect(
            req.anchor_rect,
            tooltip_size,
            req.bar_edge,
            req.monitor_size,
            offset,
        )
    }
}

/// Clamps a tooltip typography scale factor into `[0.5, 2.5]`, defaulting to `1.0` for invalid
/// inputs.
#[must_use]
pub fn clamp_tooltip_font_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.5, 2.5)
    } else {
        1.0
    }
}

/// Normalizes tooltip text before layout and rendering:
/// - converts `\r\n` and `\r` line endings to `\n`
/// - trims leading and trailing horizontal whitespace on each line so centered lines align cleanly
/// - removes leading and trailing blank lines (which would otherwise render as empty rows with
///   excessive top/bottom padding)
#[must_use]
pub fn normalize_tooltip_text(raw: &str) -> String {
    let unified = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut lines: Vec<&str> = unified.split('\n').map(str::trim).collect();
    while lines.first().is_some_and(|line| line.is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines.join("\n")
}

fn sanitize_tooltip_font_family(family: Option<&str>) -> Option<String> {
    let trimmed = family?.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("Inter")
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn intern_tooltip_font_family(family: &str) -> Option<&'static str> {
    let trimmed = family.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("Inter")
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    static CACHE: OnceLock<Mutex<HashMap<String, &'static str>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(&interned) = guard.get(trimmed) {
        return Some(interned);
    }
    if guard.len() >= MAX_INTERNED_TOOLTIP_FONT_FAMILIES {
        return None;
    }
    let leaked: &'static str = Box::leak(trimmed.to_owned().into_boxed_str());
    guard.insert(trimmed.to_owned(), leaked);
    Some(leaked)
}

/// Builds the canonical Rune [`TextStyle`] used by both tooltip sizing and `TooltipSurface`.
///
/// Always specifies an explicit [`Family::Named`] (falling back to `"Inter"`) so
/// `rune::text::measure_with` and `TooltipSurface`'s own `CpuPanelRuntime` resolve the exact same
/// primary font even when thread-local `Family::Sans` was modified by another surface.
#[must_use]
pub fn tooltip_text_style(font_scale: f32, font_family: Option<&str>) -> TextStyle {
    let scale = clamp_tooltip_font_scale(font_scale);
    let family = font_family
        .and_then(intern_tooltip_font_family)
        .unwrap_or(DEFAULT_TOOLTIP_FONT_FAMILY);
    TextStyle::new(TOOLTIP_FONT_SIZE * scale, 400.0)
        .lh(TOOLTIP_LINE_HEIGHT * scale)
        .family(Family::Named(family))
}

/// Visual and typographic styling applied when sizing and rendering floating tooltips.
#[derive(Clone, Debug, PartialEq)]
pub struct TooltipStyle {
    /// Border thickness in logical pixels.
    pub border_width: f32,
    /// Corner radius in logical pixels.
    pub corner_radius: f32,
    /// Typography scale factor relative to the canonical `12.0pt` base font size.
    pub font_scale: f32,
    /// Optional custom sans font family stack from active theme tokens.
    pub font_family: Option<String>,
}

impl Default for TooltipStyle {
    fn default() -> Self {
        Self {
            border_width: TOOLTIP_BORDER_WIDTH,
            corner_radius: 6.0,
            font_scale: 1.0,
            font_family: None,
        }
    }
}

impl TooltipStyle {
    /// Derives [`TooltipStyle`] from active [`SemanticTokens`], normalizing typography identically
    /// to `KylverLook::from_tokens`.
    #[must_use]
    pub fn from_tokens(tokens: &SemanticTokens) -> Self {
        let typography = tokens.typography.clone().normalized();
        let radius = if tokens.base_radius.is_finite() {
            (tokens.base_radius * 1.5).clamp(0.0, 12.0)
        } else {
            6.0
        };
        let font_scale = clamp_tooltip_font_scale(typography.base_size / 12.0);
        Self {
            border_width: TOOLTIP_BORDER_WIDTH,
            corner_radius: radius,
            font_scale,
            font_family: sanitize_tooltip_font_family(Some(typography.sans.as_str())),
        }
    }
}

/// Measures a compact outer `(width, height)` for `label` using Rune's actual Parley text shaper,
/// matching `TooltipSurface`'s wrapping, font scale, font family, padding, and border chrome.
#[must_use]
pub fn estimate_tooltip_size_with_style(label: &str, style: &TooltipStyle) -> (f32, f32) {
    let normalized = normalize_tooltip_text(label);
    let safe_border = if style.border_width.is_finite() {
        style.border_width.max(0.0)
    } else {
        TOOLTIP_BORDER_WIDTH
    };
    let scale = clamp_tooltip_font_scale(style.font_scale);
    let text_style = tooltip_text_style(scale, style.font_family.as_deref());
    let chrome_x = TOOLTIP_PAD_X * 2.0 + safe_border * 2.0;
    let chrome_y = TOOLTIP_PAD_Y * 2.0 + safe_border * 2.0;
    let max_w = (TOOLTIP_MAX_WIDTH * scale.max(1.0)).round();
    let max_h = (TOOLTIP_MAX_HEIGHT * scale.max(1.0)).round();
    let max_content_w = (max_w - chrome_x).max(16.0);
    let wrap_limit = (max_content_w - TOOLTIP_WRAP_SLACK_PX).max(16.0);

    let (measured_w, measured_h) = rune::text::measure_with(
        &normalized,
        &[],
        text_style,
        Some(wrap_limit),
        RichLayoutOptions::new().wrap_anywhere(),
    );

    let content_w = if measured_w.is_finite() && measured_w > 0.0 {
        (measured_w + TOOLTIP_WRAP_SLACK_PX)
            .ceil()
            .min(max_content_w)
    } else {
        0.0
    };
    let content_h = if measured_h.is_finite() && measured_h > 0.0 {
        measured_h.ceil()
    } else {
        (TOOLTIP_LINE_HEIGHT * scale).ceil()
    };

    let est_w = (content_w + chrome_x)
        .ceil()
        .clamp(TOOLTIP_MIN_WIDTH, max_w);
    let est_h = (content_h + chrome_y)
        .ceil()
        .clamp(TOOLTIP_MIN_HEIGHT, max_h);
    (est_w, est_h)
}

/// Estimates a compact bounding width/height for a tooltip label using default tooltip typography.
#[must_use]
pub fn estimate_tooltip_size(label: &str) -> (f32, f32) {
    estimate_tooltip_size_with_style(label, &TooltipStyle::default())
}

/// Immutable snapshot of the currently visible floating tooltip for rendering inside
/// `TooltipSurface`.
#[derive(Clone, Debug, PartialEq)]
pub struct TooltipSnapshot {
    /// Widget or extension identifier owning this tooltip.
    pub owner_id: String,
    /// Normalized tooltip text label.
    pub text: String,
    /// Clamped output-local bounding rectangle for the floating tooltip surface.
    pub rect: LogicalRect,
    /// Border thickness in logical pixels.
    pub border_width: f32,
    /// Corner radius in logical pixels.
    pub corner_radius: f32,
    /// Typography scale factor used when sizing [`Self::rect`].
    pub font_scale: f32,
    /// Optional custom sans font family stack used when sizing [`Self::rect`].
    pub font_family: Option<String>,
    /// Optional Wayland `wl_output` registry global ID hosting the tooltip.
    pub monitor_global_id: Option<u32>,
}

/// Thread-safe, GPU-free floating tooltip coordinator driven by `calloop` timers inside
/// [`crate::ShellHost`].
#[derive(Debug)]
pub struct TooltipManager {
    machine: Mutex<TooltipStateMachine>,
    last_geometry: Mutex<Option<LogicalRect>>,
    style: Mutex<TooltipStyle>,
}

impl Default for TooltipManager {
    fn default() -> Self {
        Self::new()
    }
}

impl TooltipManager {
    /// Creates a new [`TooltipManager`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            machine: Mutex::new(TooltipStateMachine::new()),
            last_geometry: Mutex::new(None),
            style: Mutex::new(TooltipStyle::default()),
        }
    }

    /// Updates `(border_width, corner_radius)` styling for rendered tooltips, recomputing any
    /// active tooltip rectangle if border thickness changed.
    pub fn set_style(&self, border_width: f32, corner_radius: f32) {
        let safe_border = if border_width.is_finite() {
            border_width.max(0.0)
        } else {
            TOOLTIP_BORDER_WIDTH
        };
        let safe_radius = if corner_radius.is_finite() {
            corner_radius.max(0.0)
        } else {
            0.0
        };
        let changed = {
            let mut guard = self
                .style
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let border_changed = (guard.border_width - safe_border).abs() > 1e-4;
            guard.border_width = safe_border;
            guard.corner_radius = safe_radius;
            border_changed
        };
        if changed {
            self.recompute_visible_geometry();
        }
    }

    /// Updates typography `(font_scale, font_family)` used to size and render tooltips,
    /// recomputing any active tooltip rectangle when typography changes.
    pub fn set_typography(&self, font_scale: f32, font_family: Option<&str>) {
        let safe_scale = clamp_tooltip_font_scale(font_scale);
        let safe_family = sanitize_tooltip_font_family(font_family);
        let changed = {
            let mut guard = self
                .style
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let changed =
                (guard.font_scale - safe_scale).abs() > 1e-4 || guard.font_family != safe_family;
            guard.font_scale = safe_scale;
            guard.font_family = safe_family;
            changed
        };
        if changed {
            self.recompute_visible_geometry();
        }
    }

    /// Synchronizes tooltip border, corner radius, font scale, and sans font family from active
    /// [`SemanticTokens`], recomputing any active tooltip rectangle if sizing inputs changed.
    pub fn set_style_from_tokens(&self, tokens: &SemanticTokens) {
        let next = TooltipStyle::from_tokens(tokens);
        let sizing_changed = {
            let mut guard = self
                .style
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let sizing_changed = (guard.border_width - next.border_width).abs() > 1e-4
                || (guard.font_scale - next.font_scale).abs() > 1e-4
                || guard.font_family != next.font_family;
            *guard = next;
            sizing_changed
        };
        if sizing_changed {
            self.recompute_visible_geometry();
        }
    }

    /// Returns the currently configured `(border_width, corner_radius)`.
    #[must_use]
    pub fn style(&self) -> (f32, f32) {
        let guard = self
            .style
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (guard.border_width, guard.corner_radius)
    }

    /// Returns a snapshot of the full active [`TooltipStyle`].
    #[must_use]
    pub fn tooltip_style(&self) -> TooltipStyle {
        self.style
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns the pending or visible [`TooltipRequest`], if any.
    #[must_use]
    pub fn pending_or_visible_request(&self) -> Option<TooltipRequest> {
        let guard = self
            .machine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match guard.phase() {
            TooltipPhase::Pending { request, .. } | TooltipPhase::Visible { request, .. } => {
                Some(request.clone())
            }
            TooltipPhase::Idle | TooltipPhase::Cooldown { .. } => None,
        }
    }

    /// Returns `true` when the tooltip is currently in [`TooltipPhase::Visible`].
    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.machine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_visible()
    }

    /// Returns the currently visible tooltip request, if any.
    #[must_use]
    pub fn visible_request(&self) -> Option<TooltipRequest> {
        self.machine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .visible_request()
            .cloned()
    }

    /// Returns the next timer deadline required by the tooltip state machine, or `None` when idle.
    #[must_use]
    pub fn next_deadline(&self) -> Option<Instant> {
        self.machine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .next_deadline()
    }

    /// Returns the resolved output-local rectangle of the currently visible tooltip, if any.
    #[must_use]
    pub fn active_rect(&self) -> Option<LogicalRect> {
        *self
            .last_geometry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Returns an immutable [`TooltipSnapshot`] of the currently visible tooltip, or `None` when
    /// no tooltip is visible.
    #[must_use]
    pub fn active_snapshot(&self) -> Option<TooltipSnapshot> {
        let req = {
            let guard = self
                .machine
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.visible_request()?.clone()
        };
        let style = self.tooltip_style();
        let rect = self.active_rect().unwrap_or_else(|| {
            let est = estimate_tooltip_size_with_style(&req.text, &style);
            compute_request_tooltip_rect(&req, est, TOOLTIP_OFFSET_PX)
        });
        Some(TooltipSnapshot {
            owner_id: req.owner_id,
            text: req.text,
            rect,
            border_width: style.border_width,
            corner_radius: style.corner_radius,
            font_scale: style.font_scale,
            font_family: style.font_family,
            monitor_global_id: req.monitor_global_id,
        })
    }

    /// Records a pointer hover entry and updates tracked tooltip geometry when shown immediately.
    pub fn hover_enter(&self, request: TooltipRequest, now: Instant) -> TooltipCommand {
        let cmd = self
            .machine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .on_hover_enter(request, now);
        self.apply_geometry(&cmd);
        cmd
    }

    /// Refreshes hover liveness for `owner_id`.
    pub fn hover_heartbeat(&self, owner_id: &str, now: Instant) {
        self.machine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .on_hover_heartbeat(owner_id, now);
    }

    /// Records a pointer hover leave for `owner_id`.
    pub fn hover_leave(&self, owner_id: &str, now: Instant) -> TooltipCommand {
        let cmd = self
            .machine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .on_hover_leave(owner_id, now);
        self.apply_geometry(&cmd);
        cmd
    }

    /// Advances reveal/cooldown timers to `now`.
    pub fn tick(&self, now: Instant) -> TooltipCommand {
        let cmd = self
            .machine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .tick(now);
        self.apply_geometry(&cmd);
        cmd
    }

    /// Runs the 100 ms stale-hover watchdog check.
    pub fn watchdog_tick(&self, now: Instant, hover_alive: bool) -> TooltipCommand {
        let cmd = self
            .machine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .watchdog_tick(now, hover_alive);
        self.apply_geometry(&cmd);
        cmd
    }

    /// Synchronizes an active pending or visible tooltip's text for `(monitor_global_id, is_panel)`.
    pub fn sync_owner_texts_for_surface(
        &self,
        monitor_global_id: Option<u32>,
        is_panel: bool,
        updates: &[(String, String)],
        now: Instant,
    ) -> (bool, TooltipCommand) {
        if updates.is_empty() {
            return (false, TooltipCommand::Noop);
        }
        let (changed, cmd) = self
            .machine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sync_active_text(
                monitor_global_id,
                Some(is_panel),
                |active_owner| {
                    updates
                        .iter()
                        .find(|(id, _)| id == active_owner)
                        .map(|(_, text)| text.as_str())
                },
                now,
            );
        if changed {
            self.apply_geometry(&cmd);
        }
        (changed, cmd)
    }

    /// Immediately dismisses any visible or pending tooltip.
    pub fn dismiss(&self, now: Instant, preserve_warm: bool) -> TooltipCommand {
        let cmd = self
            .machine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .dismiss(now, preserve_warm);
        self.apply_geometry(&cmd);
        cmd
    }

    fn recompute_visible_geometry(&self) {
        let Some(req) = self.visible_request() else {
            return;
        };
        let style = self.tooltip_style();
        let est = estimate_tooltip_size_with_style(&req.text, &style);
        let rect = compute_request_tooltip_rect(&req, est, TOOLTIP_OFFSET_PX);
        *self
            .last_geometry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(rect);
    }

    fn apply_geometry(&self, cmd: &TooltipCommand) {
        match cmd {
            TooltipCommand::Show(req) => {
                let style = self.tooltip_style();
                let est = estimate_tooltip_size_with_style(&req.text, &style);
                let rect = compute_request_tooltip_rect(req, est, TOOLTIP_OFFSET_PX);
                *self
                    .last_geometry
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(rect);
            }
            TooltipCommand::Hide => {
                *self
                    .last_geometry
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            }
            TooltipCommand::Noop | TooltipCommand::ScheduleTick(_) => {}
        }
    }
}

const fn tooltip_request_matches_filter(
    request: &TooltipRequest,
    monitor_global_id: Option<u32>,
    is_panel: Option<bool>,
) -> bool {
    if let Some(expected_panel) = is_panel
        && request.is_panel != expected_panel
    {
        return false;
    }
    if let (Some(surface_gid), Some(req_gid)) = (monitor_global_id, request.monitor_global_id)
        && surface_gid != req_gid
    {
        return false;
    }
    true
}

// ============================================================================
// Anchored PopupCard, KeyboardPanel & PopupCoordinator
// ============================================================================

/// Logical bar zone / section used to group widgets for `Tab` / `Shift+Tab` panel cycling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BarSection {
    /// Leading (left/top) zone of the bar.
    Left,
    /// Left-of-center zone.
    CenterBegin,
    /// Center zone (e.g. clock / window title).
    Center,
    /// Right-of-center zone.
    CenterEnd,
    /// Trailing (right/bottom) zone of the bar.
    Right,
}

/// Computes the top-left `(x, y)` origin of a bar surface in output-local logical coordinates.
#[must_use]
pub fn bar_surface_origin(
    edge: BarEdge,
    bar_thickness: f32,
    floating_margins: Option<(f32, f32)>,
    monitor_size: (f32, f32),
) -> (f32, f32) {
    bar_surface_origin_with_bleed(edge, bar_thickness, floating_margins, monitor_size, 0.0)
}

/// Computes the top-left `(x, y)` origin of a bar surface accounting for optional floating
/// margins and shadow bleed expansion.
#[must_use]
pub fn bar_surface_origin_with_bleed(
    edge: BarEdge,
    bar_thickness: f32,
    floating_margins: Option<(f32, f32)>,
    monitor_size: (f32, f32),
    shadow_bleed: f32,
) -> (f32, f32) {
    let mon_w = monitor_size.0.max(320.0);
    let mon_h = monitor_size.1.max(240.0);
    let thickness = bar_thickness.max(0.0);
    let floating = floating_margins.is_some();
    let (fx, fy) = floating_margins.map_or((0.0, 0.0), |(mx, my)| (mx.max(0.0), my.max(0.0)));
    let insets = compute_bar_bleed_insets(edge, (mon_w, mon_h), floating_margins, shadow_bleed);

    match edge {
        BarEdge::Top => {
            let bar_w = if floating {
                (mon_w - 2.0 * fx).max(320.0).min(mon_w)
            } else {
                mon_w
            };
            let surface_w = bar_w + 2.0 * insets.side;
            (
                ((mon_w - surface_w) * 0.5).max(0.0),
                (fy - insets.outer).max(0.0),
            )
        }
        BarEdge::Bottom => {
            let bar_w = if floating {
                (mon_w - 2.0 * fx).max(320.0).min(mon_w)
            } else {
                mon_w
            };
            let surface_w = bar_w + 2.0 * insets.side;
            let surface_h = thickness + insets.outer + insets.inward;
            let margin_bottom = (fy - insets.outer).max(0.0);
            (
                ((mon_w - surface_w) * 0.5).max(0.0),
                (mon_h - surface_h - margin_bottom).max(0.0),
            )
        }
        BarEdge::Left => {
            let bar_h = if floating {
                (mon_h - 2.0 * fy).max(240.0).min(mon_h)
            } else {
                mon_h
            };
            let surface_h = bar_h + 2.0 * insets.side;
            (
                (fx - insets.outer).max(0.0),
                ((mon_h - surface_h) * 0.5).max(0.0),
            )
        }
        BarEdge::Right => {
            let bar_h = if floating {
                (mon_h - 2.0 * fy).max(240.0).min(mon_h)
            } else {
                mon_h
            };
            let surface_h = bar_h + 2.0 * insets.side;
            (
                (mon_w - thickness - insets.inward - fx).max(0.0),
                ((mon_h - surface_h) * 0.5).max(0.0),
            )
        }
    }
}

/// Translates a bar-local bounding box into output-local logical coordinates.
#[must_use]
pub fn translate_bar_rect_to_monitor(
    bar_local_rect: LogicalRect,
    edge: BarEdge,
    bar_thickness: f32,
    floating_margins: Option<(f32, f32)>,
    monitor_size: (f32, f32),
) -> LogicalRect {
    translate_bar_rect_to_monitor_with_bleed(
        bar_local_rect,
        edge,
        bar_thickness,
        floating_margins,
        monitor_size,
        0.0,
    )
}

/// Translates a bar-local bounding box into output-local logical coordinates, accounting for
/// active shadow bleed expansion.
#[must_use]
pub fn translate_bar_rect_to_monitor_with_bleed(
    bar_local_rect: LogicalRect,
    edge: BarEdge,
    bar_thickness: f32,
    floating_margins: Option<(f32, f32)>,
    monitor_size: (f32, f32),
    shadow_bleed: f32,
) -> LogicalRect {
    let (ox, oy) = bar_surface_origin_with_bleed(
        edge,
        bar_thickness,
        floating_margins,
        monitor_size,
        shadow_bleed,
    );
    LogicalRect {
        x: bar_local_rect.x + ox,
        y: bar_local_rect.y + oy,
        width: bar_local_rect.width,
        height: bar_local_rect.height,
    }
}

/// Computes a section-aware fallback anchor rectangle in output-local coordinates when no live
/// `El::on_layout` bounding box has been captured yet.
#[must_use]
pub fn fallback_anchor_for_section(
    section: BarSection,
    bar_edge: BarEdge,
    bar_thickness: f32,
    floating_margins: Option<(f32, f32)>,
    gaps_out: f32,
    monitor_size: (f32, f32),
) -> LogicalRect {
    let mon_w = monitor_size.0.max(320.0);
    let mon_h = monitor_size.1.max(240.0);
    let thickness = bar_thickness.max(1.0);
    let edge_margin = gaps_out.max(8.0);
    let slot = 40.0_f32;
    let (origin_x, origin_y) =
        bar_surface_origin(bar_edge, thickness, floating_margins, (mon_w, mon_h));

    if bar_edge.is_horizontal() {
        let min_x = (origin_x + edge_margin).min((mon_w - slot).max(0.0));
        let max_x = (mon_w - origin_x - edge_margin - slot).max(min_x);
        let x = match section {
            BarSection::Left => min_x,
            BarSection::CenterBegin => (mon_w * 0.5 - slot * 2.0).clamp(min_x, max_x),
            BarSection::Center => (mon_w * 0.5 - slot * 0.5).clamp(min_x, max_x),
            BarSection::CenterEnd => (mon_w * 0.5 + slot).clamp(min_x, max_x),
            BarSection::Right => max_x,
        };
        LogicalRect {
            x,
            y: origin_y,
            width: slot,
            height: thickness,
        }
    } else {
        let min_y = (origin_y + edge_margin).min((mon_h - slot).max(0.0));
        let max_y = (mon_h - origin_y - edge_margin - slot).max(min_y);
        let y = match section {
            BarSection::Left => min_y,
            BarSection::CenterBegin => (mon_h * 0.5 - slot * 2.0).clamp(min_y, max_y),
            BarSection::Center => (mon_h * 0.5 - slot * 0.5).clamp(min_y, max_y),
            BarSection::CenterEnd => (mon_h * 0.5 + slot).clamp(min_y, max_y),
            BarSection::Right => max_y,
        };
        LogicalRect {
            x: origin_x,
            y,
            width: thickness,
            height: slot,
        }
    }
}

/// Recorded output-local bounding box for a rendered bar widget.
#[derive(Clone, Debug, PartialEq)]
pub struct BarWidgetAnchor {
    /// Widget or extension identifier.
    pub owner_id: String,
    /// Output connector name (e.g. `"DP-1"`).
    pub monitor_name: String,
    /// Optional Wayland `wl_output` registry global ID.
    pub monitor_global_id: Option<u32>,
    /// Bar section containing this widget.
    pub section: BarSection,
    /// Ordering index within [`Self::section`].
    pub order: usize,
    /// Output-local logical bounding rectangle.
    pub rect: LogicalRect,
    /// Whether this widget opens a panel participating in `Tab` / `Shift+Tab` cycling.
    pub has_panel: bool,
}

/// Thread-safe registry of live bar widget anchor rectangles keyed by `(monitor_name, owner_id)`.
#[derive(Debug, Default)]
pub struct BarAnchorRegistry {
    entries: Mutex<BTreeMap<(String, String), BarWidgetAnchor>>,
}

impl BarAnchorRegistry {
    /// Creates an empty [`BarAnchorRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records or updates a widget's output-local anchor rectangle.
    ///
    /// Ignores non-finite or zero-area rectangles so unlaid-out widgets never clobber valid anchors.
    pub fn record(&self, anchor: BarWidgetAnchor) {
        let r = anchor.rect;
        if !r.x.is_finite()
            || !r.y.is_finite()
            || !r.width.is_finite()
            || !r.height.is_finite()
            || r.width <= 0.0
            || r.height <= 0.0
        {
            return;
        }
        let key = (anchor.monitor_name.clone(), anchor.owner_id.clone());
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key, anchor);
    }

    /// Looks up a captured anchor for `owner_id` on `monitor_name` / `monitor_global_id`.
    #[must_use]
    pub fn get(
        &self,
        monitor_name: Option<&str>,
        monitor_global_id: Option<u32>,
        owner_id: &str,
    ) -> Option<BarWidgetAnchor> {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let normalized_name = monitor_name.filter(|s| !s.is_empty());

        if let Some(name) = normalized_name
            && let Some(exact) = guard.get(&(name.to_owned(), owner_id.to_owned()))
        {
            return Some(exact.clone());
        }

        if let Some(gid) = monitor_global_id
            && let Some(by_gid) = guard
                .values()
                .find(|entry| entry.owner_id == owner_id && entry.monitor_global_id == Some(gid))
        {
            return Some(by_gid.clone());
        }

        let has_concrete_monitors = guard
            .values()
            .any(|entry| entry.monitor_name != "primary" || entry.monitor_global_id.is_some());
        let concrete_monitor_requested =
            normalized_name.is_some_and(|n| n != "primary") || monitor_global_id.is_some();

        if (!concrete_monitor_requested || !has_concrete_monitors)
            && let Some(primary) = guard.get(&("primary".to_owned(), owner_id.to_owned()))
        {
            return Some(primary.clone());
        }

        if normalized_name.is_none() && monitor_global_id.is_none() {
            return guard
                .values()
                .find(|entry| entry.owner_id == owner_id)
                .cloned();
        }

        None
    }

    /// Returns any recorded anchor for `owner_id` across connected monitors.
    #[must_use]
    pub fn any_for_owner(&self, owner_id: &str) -> Option<BarWidgetAnchor> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .find(|entry| entry.owner_id == owner_id)
            .cloned()
    }

    /// Returns all recorded widget anchors matching `monitor_name` or `monitor_global_id`.
    #[must_use]
    pub fn anchors_for_monitor(
        &self,
        monitor_name: Option<&str>,
        monitor_global_id: Option<u32>,
    ) -> Vec<BarWidgetAnchor> {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let normalized_name = monitor_name.filter(|s| !s.is_empty());

        if normalized_name.is_some() || monitor_global_id.is_some() {
            let concrete: Vec<BarWidgetAnchor> = guard
                .values()
                .filter(|entry| {
                    let name_matches = normalized_name.is_some_and(|n| entry.monitor_name == n);
                    let gid_matches =
                        monitor_global_id.is_some_and(|gid| entry.monitor_global_id == Some(gid));
                    name_matches || gid_matches
                })
                .cloned()
                .collect();
            if !concrete.is_empty() {
                return concrete;
            }
            let has_other_concrete_monitors = guard
                .values()
                .any(|entry| entry.monitor_name != "primary" || entry.monitor_global_id.is_some());
            if !has_other_concrete_monitors {
                return guard
                    .values()
                    .filter(|entry| entry.monitor_name == "primary")
                    .cloned()
                    .collect();
            }
            return Vec::new();
        }

        let primary_only: Vec<BarWidgetAnchor> = guard
            .values()
            .filter(|entry| entry.monitor_name == "primary")
            .cloned()
            .collect();
        if !primary_only.is_empty() {
            primary_only
        } else {
            guard.values().cloned().collect()
        }
    }

    /// Removes all anchors associated with connector `monitor_name`.
    pub fn clear_monitor(&self, monitor_name: &str) {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|(mon, _), _| mon != monitor_name);
    }

    /// Removes all anchors associated with `wl_output` global `monitor_global_id`.
    pub fn clear_monitor_global_id(&self, monitor_global_id: u32) {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|_, entry| entry.monitor_global_id != Some(monitor_global_id));
    }

    /// Returns the total number of recorded `(monitor, widget)` anchor entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Returns `true` if no widget anchors have been recorded yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Computes an anchored popup or panel card rectangle clamped within `monitor_size` with `gaps_out`
/// screen-edge margins.
#[must_use]
pub fn compute_popup_rect(
    anchor_rect: LogicalRect,
    popup_size: (f32, f32),
    bar_edge: BarEdge,
    bar_thickness: f32,
    gaps_out: f32,
    monitor_size: (f32, f32),
) -> LogicalRect {
    let margin = gaps_out.max(0.0);
    let clearance = bar_thickness.max(0.0);
    let mon_w = monitor_size.0.max(320.0);
    let mon_h = monitor_size.1.max(240.0);
    let avail_w = if bar_edge.is_vertical() {
        (mon_w - clearance - margin * 2.0).max(120.0)
    } else {
        (mon_w - margin * 2.0).max(120.0)
    };
    let avail_h = if bar_edge.is_horizontal() {
        (mon_h - clearance - margin * 2.0).max(48.0)
    } else {
        (mon_h - margin * 2.0).max(48.0)
    };
    let pw = popup_size.0.clamp(120.0, avail_w);
    let ph = popup_size.1.clamp(48.0, avail_h);

    let max_x = (mon_w - pw - margin).max(margin);
    let max_y = (mon_h - ph - margin).max(margin);

    let (raw_x, raw_y) = match bar_edge {
        BarEdge::Top => (
            anchor_rect.x + anchor_rect.width * 0.5 - pw * 0.5,
            clearance + margin,
        ),
        BarEdge::Bottom => (
            anchor_rect.x + anchor_rect.width * 0.5 - pw * 0.5,
            mon_h - clearance - margin - ph,
        ),
        BarEdge::Left => (
            clearance + margin,
            anchor_rect.y + anchor_rect.height * 0.5 - ph * 0.5,
        ),
        BarEdge::Right => (
            mon_w - clearance - margin - pw,
            anchor_rect.y + anchor_rect.height * 0.5 - ph * 0.5,
        ),
    };

    LogicalRect {
        x: raw_x.round().clamp(margin, max_x),
        y: raw_y.round().clamp(margin, max_y),
        width: pw,
        height: ph,
    }
}

/// Specification for a lightweight anchored popup card.
#[derive(Clone, Debug, PartialEq)]
pub struct PopupCardSpec {
    /// Widget or extension ID owning this popup card.
    pub owner_id: String,
    /// Stable panel identifier.
    pub panel_id: String,
    /// Bar section containing the owner widget.
    pub section: BarSection,
    /// Output-local anchor rectangle of the triggering bar widget.
    pub anchor_rect: LogicalRect,
    /// Desired logical `(width, height)` of the card.
    pub size: (f32, f32),
    /// Optional maximum height in logical pixels.
    pub max_height: Option<f32>,
    /// Edge where the host bar is attached.
    pub bar_edge: BarEdge,
    /// Thickness of the host bar in logical pixels.
    pub bar_thickness: f32,
    /// Outer margin between the card and output/bar edges.
    pub gaps_out: f32,
    /// Logical `(width, height)` of the host output.
    pub monitor_size: (f32, f32),
    /// Optional Wayland `wl_output` global ID.
    pub monitor_global_id: Option<u32>,
    /// Whether outside clicks dismiss the popup card.
    pub outside_click_dismiss: bool,
}

impl PopupCardSpec {
    /// Computes the clamped output-local rectangle for this popup card.
    #[must_use]
    pub fn resolved_rect(&self) -> LogicalRect {
        compute_popup_rect(
            self.anchor_rect,
            self.size,
            self.bar_edge,
            self.bar_thickness,
            self.gaps_out,
            self.monitor_size,
        )
    }
}

/// Specification for a keyboard-navigable anchored panel with focus priming.
#[derive(Clone, Debug, PartialEq)]
pub struct KeyboardPanelSpec {
    /// Widget or extension ID owning this panel.
    pub owner_id: String,
    /// Stable panel identifier.
    pub panel_id: String,
    /// Bar section containing the owner widget.
    pub section: BarSection,
    /// Output-local anchor rectangle of the triggering bar widget.
    pub anchor_rect: LogicalRect,
    /// Desired logical `(width, height)` of the anchored card.
    pub card_size: (f32, f32),
    /// Edge where the host bar is attached.
    pub bar_edge: BarEdge,
    /// Thickness of the host bar in logical pixels.
    pub bar_thickness: f32,
    /// Outer margin between the card and output/bar edges.
    pub gaps_out: f32,
    /// Logical `(width, height)` of the host output.
    pub monitor_size: (f32, f32),
    /// Optional Wayland `wl_output` global ID.
    pub monitor_global_id: Option<u32>,
    /// Duration of the initial [`KeyboardMode::Exclusive`] focus-priming window.
    pub focus_prime_duration: Duration,
}

impl KeyboardPanelSpec {
    /// Computes the anchored card's position inside the output backdrop.
    #[must_use]
    pub fn card_rect(&self) -> LogicalRect {
        compute_popup_rect(
            self.anchor_rect,
            self.card_size,
            self.bar_edge,
            self.bar_thickness,
            self.gaps_out,
            self.monitor_size,
        )
    }

    /// Returns the effective [`KeyboardMode`] at `now` given `opened_at`.
    #[must_use]
    pub fn keyboard_mode_at(&self, opened_at: Instant, now: Instant) -> KeyboardMode {
        if now.saturating_duration_since(opened_at) < self.focus_prime_duration {
            KeyboardMode::Exclusive
        } else {
            KeyboardMode::OnDemand
        }
    }
}

/// Unified descriptor for an active anchored popout managed by [`PopupCoordinator`].
#[derive(Clone, Debug, PartialEq)]
pub enum PopoutKind {
    /// Lightweight anchored popup card.
    Card(PopupCardSpec),
    /// Full keyboard-navigable anchored panel.
    KeyboardPanel(KeyboardPanelSpec),
}

impl PopoutKind {
    /// Returns the bar widget/extension ID that owns this popout.
    #[must_use]
    pub fn owner_id(&self) -> &str {
        match self {
            Self::Card(c) => &c.owner_id,
            Self::KeyboardPanel(p) => &p.owner_id,
        }
    }

    /// Returns the bar section containing the owner widget.
    #[must_use]
    pub const fn section(&self) -> BarSection {
        match self {
            Self::Card(c) => c.section,
            Self::KeyboardPanel(p) => p.section,
        }
    }

    /// Returns the target `wl_output` global ID, if bound to a specific output.
    #[must_use]
    pub const fn monitor_global_id(&self) -> Option<u32> {
        match self {
            Self::Card(c) => c.monitor_global_id,
            Self::KeyboardPanel(p) => p.monitor_global_id,
        }
    }

    /// Returns the anchored card's resolved output-local rectangle.
    #[must_use]
    pub fn card_rect(&self) -> LogicalRect {
        match self {
            Self::Card(c) => c.resolved_rect(),
            Self::KeyboardPanel(p) => p.card_rect(),
        }
    }

    /// Returns the host bar edge, thickness, and output logical size.
    #[must_use]
    pub const fn bar_geometry(&self) -> (BarEdge, f32, (f32, f32)) {
        match self {
            Self::Card(c) => (c.bar_edge, c.bar_thickness, c.monitor_size),
            Self::KeyboardPanel(p) => (p.bar_edge, p.bar_thickness, p.monitor_size),
        }
    }
}

/// Focus-priming lifecycle for an active [`KeyboardPanelSpec`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusPrimePhase {
    /// Within the exclusive focus-priming window.
    PrimingExclusive {
        /// Timestamp when priming ends and keyboard mode relaxes to [`KeyboardMode::OnDemand`].
        until: Instant,
    },
    /// Priming complete; panel operates with [`KeyboardMode::OnDemand`].
    OnDemand,
    /// Not a keyboard panel (no focus priming required).
    NotApplicable,
}

/// State tracked for the single active popup/panel in [`PopupCoordinator`].
#[derive(Clone, Debug, PartialEq)]
pub struct ActivePopout {
    /// Specification of the active popout.
    pub kind: PopoutKind,
    /// Optional sub-panel / popup identifier (e.g., `"manage"` or `"dbusmenu"` inside
    /// `"kylver.tray"`) forwarded to `PanelCtx::panel_id` while `kind.owner_id()` remains the
    /// owning extension ID.
    pub content_panel_id: Option<String>,
    /// Timestamp when this popout was opened.
    pub opened_at: Instant,
    /// Focus-priming phase.
    pub focus_phase: FocusPrimePhase,
}

impl ActivePopout {
    /// Returns the active [`KeyboardMode`] for this popout.
    #[must_use]
    pub const fn active_keyboard_mode(&self) -> KeyboardMode {
        match self.focus_phase {
            FocusPrimePhase::PrimingExclusive { .. } => KeyboardMode::Exclusive,
            FocusPrimePhase::OnDemand | FocusPrimePhase::NotApplicable => KeyboardMode::OnDemand,
        }
    }
}

/// Transition returned by [`PopupCoordinator::request_popout`].
#[derive(Clone, Debug, PartialEq)]
pub enum PopoutTransition {
    /// Opened a new popout when none was previously active.
    Opened {
        /// Newly opened popout.
        active: ActivePopout,
    },
    /// Closed a previous popout and opened the new one.
    Replaced {
        /// Owner ID of the replaced popout.
        previous_owner: String,
        /// Newly opened popout.
        active: ActivePopout,
    },
    /// Request targeted the currently active owner with `toggle_if_same = true`, closing it.
    ToggledOff {
        /// Owner ID of the closed popout.
        previous_owner: String,
    },
}

/// Hit-testable bar widget target registered for single-click bar switching and `Tab` / `Shift+Tab`
/// panel cycling.
#[derive(Clone, Debug, PartialEq)]
pub struct BarHitTarget {
    /// Widget or extension identifier.
    pub owner_id: String,
    /// Bar section containing this widget.
    pub section: BarSection,
    /// Ordering index within [`Self::section`].
    pub order: usize,
    /// Output-local logical bounding rectangle.
    pub rect: LogicalRect,
    /// Optional Wayland `wl_output` global ID.
    pub monitor_global_id: Option<u32>,
    /// Whether this bar widget opens a panel participating in same-section cycling.
    pub has_panel: bool,
}

/// Result of clicking on a [`KeyboardPanelSpec`] fullscreen backdrop.
#[derive(Clone, Debug, PartialEq)]
pub enum BackdropClickOutcome {
    /// Click landed inside the anchored panel card itself (do not dismiss).
    InsideCard,
    /// Click landed on another bar widget inside the bar strip; dismiss and forward click.
    ForwardToBarWidget {
        /// Owner ID of the clicked bar widget.
        target_owner_id: String,
        /// Output-local rectangle of the clicked bar widget.
        target_rect: LogicalRect,
        /// Click coordinates `(x, y)` in output-local points.
        point: (f32, f32),
    },
    /// Click landed outside the card (desktop backdrop, empty bar strip, or same owner).
    Dismiss,
}

/// Coordinates single-active-popup state, `active_popout_owner` tracking, focus priming,
/// single-click bar-strip forwarding, secondary-monitor dismiss helpers, and `Tab` / `Shift+Tab`
/// same-section panel cycling.
#[derive(Clone, Debug, Default)]
pub struct PopupCoordinator {
    active: Option<ActivePopout>,
    bar_targets: Vec<BarHitTarget>,
}

impl PopupCoordinator {
    /// Creates an empty [`PopupCoordinator`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the currently active popout, if any.
    #[must_use]
    pub const fn active(&self) -> Option<&ActivePopout> {
        self.active.as_ref()
    }

    /// Returns the resolved output-local card rectangle for the currently active popout, if any.
    #[must_use]
    pub fn active_rect(&self) -> Option<LogicalRect> {
        self.active.as_ref().map(|a| a.kind.card_rect())
    }

    /// Returns the ID of the bar widget currently owning an open popup/panel.
    #[must_use]
    pub fn active_popout_owner(&self) -> Option<&str> {
        self.active.as_ref().map(|a| a.kind.owner_id())
    }

    /// Returns the optional sub-panel / popup content identifier for the active popout, if any.
    #[must_use]
    pub fn active_content_panel_id(&self) -> Option<&str> {
        self.active
            .as_ref()
            .and_then(|a| a.content_panel_id.as_deref())
    }

    /// Looks up a registered [`BarHitTarget`] for `owner_id` on `monitor_global_id`.
    #[must_use]
    pub fn find_bar_target(
        &self,
        owner_id: &str,
        monitor_global_id: Option<u32>,
    ) -> Option<&BarHitTarget> {
        self.bar_targets
            .iter()
            .find(|t| t.owner_id == owner_id && t.monitor_global_id == monitor_global_id)
            .or_else(|| {
                monitor_global_id
                    .is_none()
                    .then(|| self.bar_targets.iter().find(|t| t.owner_id == owner_id))
                    .flatten()
            })
    }

    /// Requests opening (or toggling) a popup or keyboard panel, enforcing the single-active-popup
    /// invariant.
    pub fn request_popout(
        &mut self,
        kind: PopoutKind,
        toggle_if_same: bool,
        now: Instant,
    ) -> PopoutTransition {
        self.request_popout_with_content_id(kind, None, toggle_if_same, now)
    }

    /// Requests opening (or toggling) a popup or keyboard panel with an optional sub-panel
    /// `content_panel_id`, enforcing the single-active-popup invariant.
    ///
    /// When `toggle_if_same` is `true`, an existing popout owned by the same extension toggles off
    /// only when its normalized `content_panel_id` also matches; switching to a different sub-panel
    /// within the same extension returns [`PopoutTransition::Replaced`].
    pub fn request_popout_with_content_id(
        &mut self,
        kind: PopoutKind,
        content_panel_id: Option<String>,
        toggle_if_same: bool,
        now: Instant,
    ) -> PopoutTransition {
        let next_owner = kind.owner_id().to_owned();
        let normalized_content = content_panel_id
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty() && id != &next_owner);
        if let Some(prev) = self.active.take() {
            let prev_owner = prev.kind.owner_id().to_owned();
            if toggle_if_same
                && prev_owner == next_owner
                && prev.content_panel_id == normalized_content
            {
                return PopoutTransition::ToggledOff {
                    previous_owner: prev_owner,
                };
            }
            let active = build_active_popout(kind, normalized_content, now);
            self.active = Some(active.clone());
            return PopoutTransition::Replaced {
                previous_owner: prev_owner,
                active,
            };
        }

        let active = build_active_popout(kind, normalized_content, now);
        self.active = Some(active.clone());
        PopoutTransition::Opened { active }
    }

    /// Convenience helper for opening or toggling an anchored popup card using default top bar
    /// thickness (`30px`) and gaps (`8px`).
    pub fn request_anchored_card(
        &mut self,
        owner_id: impl Into<String>,
        anchor_rect: LogicalRect,
        size: (f32, f32),
        monitor_size: (f32, f32),
        monitor_global_id: Option<u32>,
        now: Instant,
    ) -> PopoutTransition {
        let owner = owner_id.into();
        let section = self
            .bar_targets
            .iter()
            .find(|t| t.owner_id == owner && t.monitor_global_id == monitor_global_id)
            .map_or(BarSection::Right, |t| t.section);
        let spec = PopupCardSpec {
            panel_id: format!("popup:{owner}"),
            owner_id: owner,
            section,
            anchor_rect,
            size,
            max_height: None,
            bar_edge: BarEdge::Top,
            bar_thickness: 30.0,
            gaps_out: 8.0,
            monitor_size,
            monitor_global_id,
            outside_click_dismiss: true,
        };
        self.request_popout(PopoutKind::Card(spec), true, now)
    }

    /// Dismisses the currently active popout, returning it if one was open.
    pub fn dismiss(&mut self) -> Option<ActivePopout> {
        self.active.take()
    }

    /// Dismisses the active popout only if it is owned by `owner_id`.
    pub fn dismiss_if_owner(&mut self, owner_id: &str) -> bool {
        if self.active_popout_owner() == Some(owner_id) {
            self.active = None;
            true
        } else {
            false
        }
    }

    /// Dismisses the active popout for a `close_panel` / `close_popup` request issued by `ext_id`.
    ///
    /// - When `panel_id` is `None` or blank, dismisses any currently active popout.
    /// - When `panel_id` is `Some(req)`, dismisses if the active popout is directly owned by `req`,
    ///   OR if it is owned by `ext_id` and either `req == ext_id` or `active.content_panel_id`
    ///   matches `req`.
    pub fn dismiss_if_owner_or_content(&mut self, ext_id: &str, panel_id: Option<&str>) -> bool {
        let Some(req) = panel_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return self.dismiss().is_some();
        };
        let matches = self.active.as_ref().is_some_and(|active| {
            let owner = active.kind.owner_id();
            owner == req
                || (owner == ext_id
                    && (req == ext_id || active.content_panel_id.as_deref() == Some(req)))
        });
        if matches {
            self.active = None;
            true
        } else {
            false
        }
    }

    /// Dismisses the active popout if it is anchored on `monitor_global_id`.
    pub fn dismiss_for_monitor(&mut self, monitor_global_id: u32) -> Option<ActivePopout> {
        if self
            .active
            .as_ref()
            .is_some_and(|a| a.kind.monitor_global_id() == Some(monitor_global_id))
        {
            self.active.take()
        } else {
            None
        }
    }

    /// Advances the 75 ms [`KeyboardMode::Exclusive`] → [`KeyboardMode::OnDemand`] focus-priming
    /// state machine to `now`. Returns `true` on the transition into `OnDemand`.
    pub fn advance_focus_prime(&mut self, now: Instant) -> bool {
        let Some(active) = &mut self.active else {
            return false;
        };
        if let FocusPrimePhase::PrimingExclusive { until } = active.focus_phase
            && now >= until
        {
            active.focus_phase = FocusPrimePhase::OnDemand;
            return true;
        }
        false
    }

    /// Registers or updates a hit-testable bar widget target.
    pub fn register_bar_target(&mut self, target: BarHitTarget) {
        if let Some(existing) = self.bar_targets.iter_mut().find(|t| {
            t.owner_id == target.owner_id && t.monitor_global_id == target.monitor_global_id
        }) {
            *existing = target;
        } else {
            self.bar_targets.push(target);
        }
    }

    /// Removes all registered bar hit targets associated with `monitor_global_id`.
    pub fn clear_bar_targets_for_monitor(&mut self, monitor_global_id: Option<u32>) {
        self.bar_targets
            .retain(|t| t.monitor_global_id != monitor_global_id);
    }

    /// Resolves a click at `(x, y)` on the active panel's fullscreen dismiss backdrop.
    #[must_use]
    pub fn handle_backdrop_click(&self, x: f32, y: f32) -> BackdropClickOutcome {
        let Some(active) = &self.active else {
            return BackdropClickOutcome::Dismiss;
        };
        if active.kind.card_rect().contains(x, y) {
            return BackdropClickOutcome::InsideCard;
        }

        let (bar_edge, bar_thickness, monitor_size) = active.kind.bar_geometry();
        if is_point_in_bar_strip(x, y, bar_edge, bar_thickness, monitor_size) {
            let monitor = active.kind.monitor_global_id();
            let current_owner = active.kind.owner_id();
            if let Some(hit) = self
                .bar_targets
                .iter()
                .find(|t| t.monitor_global_id == monitor && t.rect.contains(x, y))
            {
                if hit.owner_id == current_owner {
                    return BackdropClickOutcome::Dismiss;
                }
                return BackdropClickOutcome::ForwardToBarWidget {
                    target_owner_id: hit.owner_id.clone(),
                    target_rect: hit.rect,
                    point: (x, y),
                };
            }
        }

        BackdropClickOutcome::Dismiss
    }

    /// Cycles to the next (`forward = true`, `Tab`) or previous (`forward = false`, `Shift+Tab`)
    /// panel-capable widget in the same [`BarSection`] on the active panel's monitor.
    #[must_use]
    pub fn cycle_same_section_panel(&self, forward: bool) -> Option<&BarHitTarget> {
        let active = self.active.as_ref()?;
        let section = active.kind.section();
        let monitor = active.kind.monitor_global_id();
        let current_owner = active.kind.owner_id();

        let mut peers: Vec<&BarHitTarget> = self
            .bar_targets
            .iter()
            .filter(|t| t.has_panel && t.section == section && t.monitor_global_id == monitor)
            .collect();
        if peers.len() < 2 {
            return None;
        }
        peers.sort_by(|a, b| {
            a.order
                .cmp(&b.order)
                .then_with(|| a.owner_id.cmp(&b.owner_id))
        });

        let idx = peers.iter().position(|t| t.owner_id == current_owner)?;
        let next_idx = if forward {
            (idx + 1) % peers.len()
        } else {
            (idx + peers.len() - 1) % peers.len()
        };
        peers.get(next_idx).copied()
    }

    /// Returns all connected secondary outputs excluding the active panel's monitor.
    #[must_use]
    pub fn secondary_dismiss_monitors<'a>(
        &self,
        outputs: &'a BTreeMap<u32, OutputInfo>,
    ) -> Vec<&'a OutputInfo> {
        let Some(active) = &self.active else {
            return Vec::new();
        };
        let Some(active_gid) = active.kind.monitor_global_id() else {
            return Vec::new();
        };
        outputs
            .values()
            .filter(|out| out.global_name != active_gid)
            .collect()
    }
}

fn build_active_popout(
    kind: PopoutKind,
    content_panel_id: Option<String>,
    now: Instant,
) -> ActivePopout {
    let focus_phase = match &kind {
        PopoutKind::KeyboardPanel(panel) => {
            if panel.focus_prime_duration.is_zero() {
                FocusPrimePhase::OnDemand
            } else {
                FocusPrimePhase::PrimingExclusive {
                    until: now + panel.focus_prime_duration,
                }
            }
        }
        PopoutKind::Card(_) => FocusPrimePhase::NotApplicable,
    };
    ActivePopout {
        kind,
        content_panel_id,
        opened_at: now,
        focus_phase,
    }
}

/// Returns `true` if output-local point `(x, y)` lies inside the bar's screen-edge strip.
#[must_use]
pub fn is_point_in_bar_strip(
    x: f32,
    y: f32,
    bar_edge: BarEdge,
    bar_thickness: f32,
    monitor_size: (f32, f32),
) -> bool {
    let t = bar_thickness.max(0.0);
    match bar_edge {
        BarEdge::Top => y >= 0.0 && y < t,
        BarEdge::Bottom => y >= (monitor_size.1 - t) && y <= monitor_size.1,
        BarEdge::Left => x >= 0.0 && x < t,
        BarEdge::Right => x >= (monitor_size.0 - t) && x <= monitor_size.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bar_anchor_registry_isolates_monitors_and_ignores_invalid_rects() {
        let reg = BarAnchorRegistry::new();
        assert!(reg.is_empty());

        // Zero-area or NaN rect is ignored.
        reg.record(BarWidgetAnchor {
            owner_id: "clock".to_owned(),
            monitor_name: "DP-1".to_owned(),
            monitor_global_id: Some(10),
            section: BarSection::Center,
            order: 0,
            rect: LogicalRect {
                x: 100.0,
                y: 0.0,
                width: 0.0,
                height: 30.0,
            },
            has_panel: true,
        });
        assert!(reg.is_empty());

        reg.record(BarWidgetAnchor {
            owner_id: "clock".to_owned(),
            monitor_name: "DP-1".to_owned(),
            monitor_global_id: Some(10),
            section: BarSection::Center,
            order: 0,
            rect: LogicalRect {
                x: 900.0,
                y: 0.0,
                width: 120.0,
                height: 30.0,
            },
            has_panel: true,
        });
        reg.record(BarWidgetAnchor {
            owner_id: "clock".to_owned(),
            monitor_name: "HDMI-A-1".to_owned(),
            monitor_global_id: Some(20),
            section: BarSection::Center,
            order: 0,
            rect: LogicalRect {
                x: 600.0,
                y: 0.0,
                width: 120.0,
                height: 30.0,
            },
            has_panel: true,
        });

        assert_eq!(reg.len(), 2);
        let dp1 = reg.get(Some("DP-1"), Some(10), "clock").expect("DP-1");
        assert_eq!(dp1.rect.x, 900.0);
        let hdmi = reg.get(None, Some(20), "clock").expect("HDMI by gid");
        assert_eq!(hdmi.rect.x, 600.0);

        reg.clear_monitor_global_id(10);
        assert_eq!(reg.len(), 1);
        assert!(reg.get(Some("DP-1"), Some(10), "clock").is_none());
    }

    #[test]
    fn popup_coordinator_enforces_single_active_focus_priming_and_section_cycling() {
        let mut coord = PopupCoordinator::new();
        let t0 = Instant::now();

        coord.register_bar_target(BarHitTarget {
            owner_id: "network".to_owned(),
            section: BarSection::Right,
            order: 0,
            rect: LogicalRect {
                x: 1700.0,
                y: 0.0,
                width: 40.0,
                height: 30.0,
            },
            monitor_global_id: Some(1),
            has_panel: true,
        });
        coord.register_bar_target(BarHitTarget {
            owner_id: "audio".to_owned(),
            section: BarSection::Right,
            order: 1,
            rect: LogicalRect {
                x: 1750.0,
                y: 0.0,
                width: 40.0,
                height: 30.0,
            },
            monitor_global_id: Some(1),
            has_panel: true,
        });

        let panel_spec = KeyboardPanelSpec {
            owner_id: "network".to_owned(),
            panel_id: "panel:network".to_owned(),
            section: BarSection::Right,
            anchor_rect: LogicalRect {
                x: 1700.0,
                y: 0.0,
                width: 40.0,
                height: 30.0,
            },
            card_size: (320.0, 360.0),
            bar_edge: BarEdge::Top,
            bar_thickness: 30.0,
            gaps_out: 8.0,
            monitor_size: (1920.0, 1080.0),
            monitor_global_id: Some(1),
            focus_prime_duration: FOCUS_PRIME_DURATION,
        };

        let tr = coord.request_popout(PopoutKind::KeyboardPanel(panel_spec), true, t0);
        assert!(matches!(tr, PopoutTransition::Opened { .. }));
        assert_eq!(coord.active_popout_owner(), Some("network"));
        assert_eq!(
            coord.active().expect("active").active_keyboard_mode(),
            KeyboardMode::Exclusive
        );

        // Before 75 ms priming stays Exclusive; at 75 ms it transitions to OnDemand.
        assert!(!coord.advance_focus_prime(t0 + Duration::from_millis(50)));
        assert!(coord.advance_focus_prime(t0 + FOCUS_PRIME_DURATION));
        assert_eq!(
            coord.active().expect("active").active_keyboard_mode(),
            KeyboardMode::OnDemand
        );

        // Clicking inside card stays open; clicking audio widget forwards; clicking empty desktop dismisses.
        let card = coord.active_rect().expect("card rect");
        assert_eq!(
            coord.handle_backdrop_click(card.x + 10.0, card.y + 10.0),
            BackdropClickOutcome::InsideCard
        );
        assert!(matches!(
            coord.handle_backdrop_click(1760.0, 12.0),
            BackdropClickOutcome::ForwardToBarWidget { ref target_owner_id, .. } if target_owner_id == "audio"
        ));
        assert_eq!(
            coord.handle_backdrop_click(100.0, 500.0),
            BackdropClickOutcome::Dismiss
        );

        // Tab cycling moves to "audio".
        let next = coord.cycle_same_section_panel(true).expect("next peer");
        assert_eq!(next.owner_id, "audio");

        // Opening another owner replaces the active popout.
        let replaced = coord.request_anchored_card(
            "audio",
            LogicalRect {
                x: 1750.0,
                y: 0.0,
                width: 40.0,
                height: 30.0,
            },
            (280.0, 200.0),
            (1920.0, 1080.0),
            Some(1),
            t0 + Duration::from_millis(100),
        );
        assert!(matches!(
            replaced,
            PopoutTransition::Replaced { ref previous_owner, .. } if previous_owner == "network"
        ));
        assert_eq!(coord.active_popout_owner(), Some("audio"));

        // Re-requesting the same owner toggles it off.
        let toggled = coord.request_anchored_card(
            "audio",
            LogicalRect {
                x: 1750.0,
                y: 0.0,
                width: 40.0,
                height: 30.0,
            },
            (280.0, 200.0),
            (1920.0, 1080.0),
            Some(1),
            t0 + Duration::from_millis(150),
        );
        assert!(matches!(
            toggled,
            PopoutTransition::ToggledOff { ref previous_owner } if previous_owner == "audio"
        ));
        assert!(coord.active().is_none());
    }

    #[test]
    fn tooltip_manager_handles_initial_delay_warm_handoff_and_watchdog() {
        let mgr = TooltipManager::new();
        let t0 = Instant::now();
        let req1 = TooltipRequest {
            owner_id: "ws-1".to_owned(),
            text: "Workspace 1".to_owned(),
            anchor_rect: LogicalRect {
                x: 40.0,
                y: 0.0,
                width: 28.0,
                height: 30.0,
            },
            bar_edge: BarEdge::Top,
            is_panel: false,
            monitor_size: (1920.0, 1080.0),
            monitor_global_id: Some(1),
        };

        assert!(matches!(
            mgr.hover_enter(req1, t0),
            TooltipCommand::ScheduleTick(_)
        ));
        assert!(mgr.active_rect().is_none());

        // Reveal after 400 ms.
        assert!(matches!(
            mgr.tick(t0 + TOOLTIP_INITIAL_DELAY),
            TooltipCommand::Show(_)
        ));
        assert!(mgr.active_rect().is_some());

        // Leave starts warm cooldown; hovering neighbor within 400 ms reveals immediately (0 ms).
        let t1 = t0 + TOOLTIP_INITIAL_DELAY + Duration::from_millis(50);
        assert_eq!(mgr.hover_leave("ws-1", t1), TooltipCommand::Hide);
        assert!(mgr.active_rect().is_none());

        let req2 = TooltipRequest {
            owner_id: "ws-2".to_owned(),
            text: "Workspace 2".to_owned(),
            anchor_rect: LogicalRect {
                x: 72.0,
                y: 0.0,
                width: 28.0,
                height: 30.0,
            },
            bar_edge: BarEdge::Top,
            is_panel: false,
            monitor_size: (1920.0, 1080.0),
            monitor_global_id: Some(1),
        };
        let t2 = t1 + Duration::from_millis(100);
        assert!(matches!(mgr.hover_enter(req2, t2), TooltipCommand::Show(_)));
        assert!(mgr.active_rect().is_some());

        // Stale watchdog hides after 100 ms without heartbeat.
        assert_eq!(
            mgr.watchdog_tick(t2 + TOOLTIP_WATCHDOG_INTERVAL, true),
            TooltipCommand::Hide
        );
        assert!(mgr.active_rect().is_none());
    }

    #[test]
    fn tooltip_constants_match_runeshell_omarchy_parity() {
        assert_eq!(TOOLTIP_INITIAL_DELAY, Duration::from_millis(400));
        assert_eq!(TOOLTIP_WARM_WINDOW, Duration::from_millis(400));
        assert_eq!(TOOLTIP_WATCHDOG_INTERVAL, Duration::from_millis(100));
        assert_eq!(TOOLTIP_OFFSET_PX, 6.0);
        assert_eq!(TOOLTIP_PAD_X, 10.0);
        assert_eq!(TOOLTIP_PAD_Y, 7.0);
        assert_eq!(TOOLTIP_BORDER_WIDTH, 1.0);

        let (w, h) = estimate_tooltip_size("Hello");
        assert!(w >= 36.0);
        // 1 line (14px) + 2 * 7px padding + 2 * 1px border = 30px
        assert_eq!(h, 30.0);
    }

    #[test]
    fn compute_tooltip_rect_positions_and_clamps_across_all_four_bar_edges() {
        let mon = (1280.0, 720.0);
        let tip = (120.0, 30.0);

        // Top bar: centered horizontally on anchor, placed below +6px.
        let top_mid = compute_tooltip_rect(
            LogicalRect {
                x: 600.0,
                y: 0.0,
                width: 40.0,
                height: 30.0,
            },
            tip,
            BarEdge::Top,
            mon,
            TOOLTIP_OFFSET_PX,
        );
        assert_eq!(top_mid.x, 560.0);
        assert_eq!(top_mid.y, 36.0);

        // Top bar near left and right edges clamps within [6, mon_w - tw - 6].
        let top_left = compute_tooltip_rect(
            LogicalRect {
                x: 2.0,
                y: 0.0,
                width: 24.0,
                height: 30.0,
            },
            tip,
            BarEdge::Top,
            mon,
            TOOLTIP_OFFSET_PX,
        );
        assert_eq!(top_left.x, TOOLTIP_OFFSET_PX);
        assert_eq!(top_left.y, 36.0);

        let top_right = compute_tooltip_rect(
            LogicalRect {
                x: 1250.0,
                y: 0.0,
                width: 28.0,
                height: 30.0,
            },
            tip,
            BarEdge::Top,
            mon,
            TOOLTIP_OFFSET_PX,
        );
        assert_eq!(top_right.x, 1280.0 - 120.0 - TOOLTIP_OFFSET_PX);

        // Bottom bar: centered horizontally, placed above -6px - th.
        let bottom = compute_tooltip_rect(
            LogicalRect {
                x: 500.0,
                y: 690.0,
                width: 40.0,
                height: 30.0,
            },
            tip,
            BarEdge::Bottom,
            mon,
            TOOLTIP_OFFSET_PX,
        );
        assert_eq!(bottom.x, 460.0);
        assert_eq!(bottom.y, 690.0 - TOOLTIP_OFFSET_PX - 30.0);

        // Left bar: centered vertically, placed right +6px.
        let left = compute_tooltip_rect(
            LogicalRect {
                x: 0.0,
                y: 300.0,
                width: 36.0,
                height: 32.0,
            },
            tip,
            BarEdge::Left,
            mon,
            TOOLTIP_OFFSET_PX,
        );
        assert_eq!(left.x, 42.0);
        assert_eq!(left.y, 301.0);

        // Left bar near bottom clamps y to mon_h - th - 6.
        let left_bottom = compute_tooltip_rect(
            LogicalRect {
                x: 0.0,
                y: 700.0,
                width: 36.0,
                height: 20.0,
            },
            tip,
            BarEdge::Left,
            mon,
            TOOLTIP_OFFSET_PX,
        );
        assert_eq!(left_bottom.y, 720.0 - 30.0 - TOOLTIP_OFFSET_PX);

        // Right bar: centered vertically, placed left -6px - tw.
        let right = compute_tooltip_rect(
            LogicalRect {
                x: 1244.0,
                y: 200.0,
                width: 36.0,
                height: 32.0,
            },
            tip,
            BarEdge::Right,
            mon,
            TOOLTIP_OFFSET_PX,
        );
        assert_eq!(right.x, 1244.0 - TOOLTIP_OFFSET_PX - 120.0);
        assert_eq!(right.y, 201.0);

        // Right bar near top clamps y to TOOLTIP_OFFSET_PX.
        let right_top = compute_tooltip_rect(
            LogicalRect {
                x: 1244.0,
                y: 0.0,
                width: 36.0,
                height: 12.0,
            },
            tip,
            BarEdge::Right,
            mon,
            TOOLTIP_OFFSET_PX,
        );
        assert_eq!(right_top.y, TOOLTIP_OFFSET_PX);
    }

    #[test]
    fn compute_panel_tooltip_rect_flips_above_near_bottom_and_handles_tiny_monitors() {
        let mon = (1440.0, 900.0);
        let tip = (140.0, 30.0);

        // Plenty of room below: places below anchor +6px.
        let below = compute_panel_tooltip_rect(
            LogicalRect {
                x: 1000.0,
                y: 200.0,
                width: 40.0,
                height: 30.0,
            },
            tip,
            mon,
            TOOLTIP_OFFSET_PX,
        );
        assert_eq!(below.y, 236.0);
        assert_eq!(below.x, 950.0);

        // Near bottom edge (below_y + th > mon_h - 6): flips above anchor.
        let flipped = compute_panel_tooltip_rect(
            LogicalRect {
                x: 1000.0,
                y: 850.0,
                width: 40.0,
                height: 30.0,
            },
            tip,
            mon,
            TOOLTIP_OFFSET_PX,
        );
        assert_eq!(flipped.y, 850.0 - TOOLTIP_OFFSET_PX - 30.0);

        // Tiny monitor where tooltip is wider/taller than screen: clamps strictly to TOOLTIP_OFFSET_PX
        // with finite positive dimensions.
        let tiny = compute_panel_tooltip_rect(
            LogicalRect {
                x: 20.0,
                y: 20.0,
                width: 30.0,
                height: 20.0,
            },
            (180.0, 40.0),
            (80.0, 32.0),
            TOOLTIP_OFFSET_PX,
        );
        assert_eq!(tiny.x, TOOLTIP_OFFSET_PX);
        assert_eq!(tiny.y, TOOLTIP_OFFSET_PX);
        assert!(tiny.width.is_finite() && tiny.width >= 24.0);
        assert!(tiny.height.is_finite() && tiny.height >= 20.0);

        // Degenerate NaN inputs produce finite clamped coordinates.
        let nan_safe = compute_tooltip_rect(
            LogicalRect {
                x: f32::NAN,
                y: f32::INFINITY,
                width: -5.0,
                height: f32::NAN,
            },
            (f32::NAN, f32::NEG_INFINITY),
            BarEdge::Top,
            (f32::NAN, -10.0),
            f32::NAN,
        );
        assert!(nan_safe.x.is_finite() && nan_safe.x >= TOOLTIP_OFFSET_PX);
        assert!(nan_safe.y.is_finite() && nan_safe.y >= TOOLTIP_OFFSET_PX);
        assert!(nan_safe.width.is_finite() && nan_safe.width >= 24.0);
        assert!(nan_safe.height.is_finite() && nan_safe.height >= 20.0);

        // Extreme f32::MAX inputs never overflow to inf - inf = NaN.
        let extreme = compute_tooltip_rect(
            LogicalRect {
                x: f32::MAX,
                y: f32::MAX,
                width: f32::MAX,
                height: f32::MAX,
            },
            (f32::MAX, f32::MAX),
            BarEdge::Top,
            (f32::MAX, f32::MAX),
            f32::MAX,
        );
        assert!(extreme.x.is_finite() && extreme.x >= TOOLTIP_OFFSET_PX);
        assert!(extreme.y.is_finite() && extreme.y >= TOOLTIP_OFFSET_PX);
        assert!(extreme.width.is_finite() && extreme.width >= 24.0);
        assert!(extreme.height.is_finite() && extreme.height >= 20.0);

        let extreme_panel = compute_panel_tooltip_rect(
            LogicalRect {
                x: f32::MIN,
                y: f32::MAX,
                width: f32::MAX,
                height: f32::MAX,
            },
            (f32::MAX, f32::MAX),
            (f32::MAX, f32::MAX),
            f32::MAX,
        );
        assert!(extreme_panel.x.is_finite() && extreme_panel.x >= TOOLTIP_OFFSET_PX);
        assert!(extreme_panel.y.is_finite() && extreme_panel.y >= TOOLTIP_OFFSET_PX);
        assert!(extreme_panel.width.is_finite() && extreme_panel.width >= 24.0);
        assert!(extreme_panel.height.is_finite() && extreme_panel.height >= 20.0);
    }

    #[test]
    fn tooltip_manager_active_snapshot_tracks_lifecycle_and_style() {
        let mgr = TooltipManager::new();
        mgr.set_style(1.0, 6.0);
        assert!(mgr.active_snapshot().is_none());

        let t0 = Instant::now();
        let req = TooltipRequest {
            owner_id: "bar-launcher-btn".to_owned(),
            text: "Start Menu (Mod+Space)".to_owned(),
            anchor_rect: LogicalRect {
                x: 8.0,
                y: 0.0,
                width: 30.0,
                height: 30.0,
            },
            bar_edge: BarEdge::Top,
            is_panel: false,
            monitor_size: (1920.0, 1080.0),
            monitor_global_id: Some(7),
        };
        let _ = mgr.hover_enter(req, t0);
        // Pending tooltips are not yet visible.
        assert!(mgr.active_snapshot().is_none());

        let _ = mgr.tick(t0 + TOOLTIP_INITIAL_DELAY);
        let snap = mgr.active_snapshot().expect("visible tooltip snapshot");
        assert_eq!(snap.owner_id, "bar-launcher-btn");
        assert_eq!(snap.text, "Start Menu (Mod+Space)");
        assert_eq!(snap.border_width, 1.0);
        assert_eq!(snap.corner_radius, 6.0);
        assert_eq!(snap.monitor_global_id, Some(7));
        assert_eq!(snap.rect.y, 36.0);
        assert_eq!(snap.rect.x, TOOLTIP_OFFSET_PX);

        let _ = mgr.hover_leave("bar-launcher-btn", t0 + Duration::from_millis(450));
        assert!(mgr.active_snapshot().is_none());
    }

    #[test]
    fn normalize_tooltip_text_strips_outer_blank_lines_and_normalizes_line_endings() {
        assert_eq!(normalize_tooltip_text("  Hello  "), "Hello");
        assert_eq!(
            normalize_tooltip_text("Audio · Built-in Speaker (65%)\n"),
            "Audio · Built-in Speaker (65%)"
        );
        assert_eq!(
            normalize_tooltip_text("Line 1  \r\n  Line 2\r\n\r\n"),
            "Line 1\nLine 2"
        );
        assert_eq!(
            normalize_tooltip_text("\n\n  Title\n\n  Body  \n\n"),
            "Title\n\nBody"
        );
        assert_eq!(normalize_tooltip_text("A\n\n"), "A");
        assert_eq!(normalize_tooltip_text("   \r\n\t\n  "), "");
    }

    #[test]
    fn estimate_tooltip_size_handles_wrapping_multiline_trailing_newlines_and_font_scale() {
        // Single-line baseline matches 1 line (14px) + 2*7px pad + 2*1px border = 30px.
        let (short_w, short_h) = estimate_tooltip_size("Hello");
        assert!((TOOLTIP_MIN_WIDTH..80.0).contains(&short_w));
        assert_eq!(short_h, 30.0);

        // Trailing newlines / outer blank lines must produce identical dimensions to trimmed text.
        assert_eq!(
            estimate_tooltip_size("Audio · Built-in Speaker (65%)\n"),
            estimate_tooltip_size("Audio · Built-in Speaker (65%)")
        );
        assert_eq!(
            estimate_tooltip_size("Line 1\nLine 2\n\n"),
            estimate_tooltip_size("Line 1\nLine 2")
        );
        assert_eq!(estimate_tooltip_size("A\n\n"), estimate_tooltip_size("A"));

        // Explicit 2-line and 3-line tooltips grow by one line height per line.
        let (_, two_line_h) = estimate_tooltip_size("Line 1\nLine 2");
        let (_, three_line_h) = estimate_tooltip_size("Line 1\nLine 2\nLine 3");
        assert_eq!(two_line_h, 44.0);
        assert_eq!(three_line_h, 58.0);

        // Long single-line and multi-line strings wrap within TOOLTIP_MAX_WIDTH and grow vertically
        // instead of overflowing horizontally.
        let (long_w, long_h) = estimate_tooltip_size(
            "2026-12-13 · 16:00:00 (click for calendar · right-click to cycle format)",
        );
        assert!(long_w <= TOOLTIP_MAX_WIDTH);
        assert!(
            long_h > short_h,
            "long tooltip must wrap onto multiple lines: {long_w}x{long_h}"
        );

        let (rec_w, rec_h) = estimate_tooltip_size(
            "Record Video (Mod+Shift+R)\nLeft-click: open Video overlay · Middle-click: quick record screen · Right-click: Capture panel",
        );
        assert!(rec_w <= TOOLTIP_MAX_WIDTH);
        assert!(
            rec_h > two_line_h,
            "long second line must wrap into >= 3 lines: {rec_w}x{rec_h}"
        );

        // Font scale increases measured dimensions monotonically.
        let base_style = TooltipStyle::default();
        let scaled_style = TooltipStyle {
            font_scale: 1.5,
            ..TooltipStyle::default()
        };
        let (base_w, base_h) = estimate_tooltip_size_with_style("Volume 65%", &base_style);
        let (big_w, big_h) = estimate_tooltip_size_with_style("Volume 65%", &scaled_style);
        assert!(big_w > base_w, "1.5x font scale must widen tooltip");
        assert!(big_h > base_h, "1.5x font scale must heighten tooltip");

        // Custom monospace family shapes wider on narrow glyphs than proportional Inter.
        // Using the CSS family list `"ui-monospace, monospace"` resolves to the platform's
        // installed monospace font regardless of which specific distro font pack is present.
        let prop_style = TooltipStyle::default();
        let mono_style = TooltipStyle {
            font_family: Some("ui-monospace, monospace".to_owned()),
            ..TooltipStyle::default()
        };
        let (prop_w, _) = estimate_tooltip_size_with_style("iiiiiiiiiiiiii", &prop_style);
        let (mono_w, _) = estimate_tooltip_size_with_style("iiiiiiiiiiiiii", &mono_style);
        assert!(
            mono_w > prop_w,
            "custom monospace font must measure wider than proportional sans on narrow glyphs: mono={mono_w}, prop={prop_w}"
        );
    }

    #[test]
    fn tooltip_manager_normalizes_text_and_recomputes_rect_on_token_typography_change() {
        let mgr = TooltipManager::new();
        let t0 = Instant::now();
        let req = TooltipRequest {
            owner_id: "audio".to_owned(),
            text: "  Audio · Built-in Speaker (65%)\n\n".to_owned(),
            anchor_rect: LogicalRect {
                x: 400.0,
                y: 0.0,
                width: 32.0,
                height: 30.0,
            },
            bar_edge: BarEdge::Top,
            is_panel: false,
            monitor_size: (1920.0, 1080.0),
            monitor_global_id: Some(1),
        };
        let _ = mgr.hover_enter(req, t0);
        let _ = mgr.tick(t0 + TOOLTIP_INITIAL_DELAY);

        let snap_1x = mgr.active_snapshot().expect("visible tooltip at 1x");
        assert_eq!(snap_1x.text, "Audio · Built-in Speaker (65%)");
        assert_eq!(snap_1x.rect.height, 30.0);

        let mut tokens = SemanticTokens::dark_default();
        tokens.typography.base_size = 18.0; // 1.5x font scale
        mgr.set_style_from_tokens(&tokens);

        let snap_15x = mgr.active_snapshot().expect("visible tooltip at 1.5x");
        assert!((snap_15x.font_scale - 1.5).abs() < 1e-4);
        assert!(
            snap_15x.rect.width > snap_1x.rect.width && snap_15x.rect.height > snap_1x.rect.height,
            "updating tokens typography must live-resize visible tooltip: 1x={:?}, 1.5x={:?}",
            snap_1x.rect,
            snap_15x.rect
        );
    }

    #[test]
    fn default_inter_tooltip_sizing_ignores_thread_local_family_overrides() {
        let sample = "iiiiiiiiiiiiii";
        let baseline = estimate_tooltip_size(sample);

        let _families =
            rune::text::with_families("ui-monospace, monospace", "ui-monospace, monospace");
        let under_override_default = estimate_tooltip_size(sample);
        let under_override_explicit_inter = estimate_tooltip_size_with_style(
            sample,
            &TooltipStyle {
                font_family: Some("Inter".to_owned()),
                ..TooltipStyle::default()
            },
        );
        let under_override_mono = estimate_tooltip_size_with_style(
            sample,
            &TooltipStyle {
                font_family: Some("ui-monospace, monospace".to_owned()),
                ..TooltipStyle::default()
            },
        );

        assert_eq!(
            under_override_default, baseline,
            "default Inter tooltip sizing must stay locked to Inter despite thread-local Family::Sans override"
        );
        assert_eq!(under_override_explicit_inter, baseline);
        assert!(
            under_override_mono.0 > baseline.0,
            "explicit ui-monospace must still measure wider than Inter: mono={under_override_mono:?}, inter={baseline:?}"
        );
    }

    #[test]
    fn tooltip_style_from_tokens_normalizes_unclamped_and_non_positive_base_sizes() {
        let mut zero_tokens = SemanticTokens::dark_default();
        zero_tokens.typography.base_size = 0.0;
        let zero_style = TooltipStyle::from_tokens(&zero_tokens);
        assert!(
            (zero_style.font_scale - 0.5).abs() < 1e-6,
            "finite base_size <= 0.0 must normalize to 6.0pt (font_scale = 0.5), got {}",
            zero_style.font_scale
        );

        let mut neg_tokens = SemanticTokens::dark_default();
        neg_tokens.typography.base_size = -12.0;
        let neg_style = TooltipStyle::from_tokens(&neg_tokens);
        assert!((neg_style.font_scale - 0.5).abs() < 1e-6);

        let mut nan_tokens = SemanticTokens::dark_default();
        nan_tokens.typography.base_size = f32::NAN;
        let nan_style = TooltipStyle::from_tokens(&nan_tokens);
        assert!((nan_style.font_scale - 1.0).abs() < 1e-6);

        let mut huge_tokens = SemanticTokens::dark_default();
        huge_tokens.typography.base_size = 96.0;
        let huge_style = TooltipStyle::from_tokens(&huge_tokens);
        assert!((huge_style.font_scale - 2.5).abs() < 1e-6);
    }

    #[test]
    fn logical_rect_to_protocol_input_rect_rounds_outward_and_rejects_empty() {
        assert_eq!(
            LogicalRect {
                x: 100.0,
                y: 52.0,
                width: 380.0,
                height: 92.0,
            }
            .to_protocol_input_rect(),
            Some((100, 52, 380, 92))
        );
        assert_eq!(
            LogicalRect {
                x: 1046.4,
                y: 52.2,
                width: 380.0,
                height: 92.6,
            }
            .to_protocol_input_rect(),
            Some((1046, 52, 381, 93))
        );
        assert_eq!(
            LogicalRect {
                x: 10.0,
                y: 20.0,
                width: 0.0,
                height: 40.0,
            }
            .to_protocol_input_rect(),
            None
        );
        assert_eq!(
            LogicalRect {
                x: f32::NAN,
                y: 20.0,
                width: 100.0,
                height: 40.0,
            }
            .to_protocol_input_rect(),
            None
        );
    }

    #[test]
    fn expand_bar_rect_with_bleed_and_chrome_local_rect_match_all_edges_and_modes() {
        use crate::surface::SurfacePlacement;

        let output = (1920.0, 1080.0);
        let thickness = 30.0;
        let bleed_px = 38.0;

        for edge in [BarEdge::Top, BarEdge::Bottom, BarEdge::Left, BarEdge::Right] {
            for floating in [false, true] {
                let margins = floating.then_some((10.0, 8.0));
                let base = SurfacePlacement::Bar {
                    edge,
                    thickness,
                    floating_margin_x: 10.0,
                    floating_margin_y: 8.0,
                }
                .resolve_rect(output, floating);
                let insets = compute_bar_bleed_insets(edge, output, margins, bleed_px);
                let expanded = expand_bar_rect_with_bleed(edge, base, output, insets);
                let local = bar_chrome_local_rect(edge, base, output, insets);

                // Reconstructing output-local chrome from expanded surface + local input rect
                // must reproduce the exact visible bar rect.
                assert!((expanded.x + local.x - base.x).abs() < 1e-3);
                assert!((expanded.y + local.y - base.y).abs() < 1e-3);
                assert!((local.width - base.width).abs() < 1e-3);
                assert!((local.height - base.height).abs() < 1e-3);

                // Expanded surface must stay within monitor bounds and strictly cover base + bleed.
                assert!(expanded.x >= 0.0 && expanded.y >= 0.0);
                assert!(expanded.x + expanded.width <= output.0 + 1e-3);
                assert!(expanded.y + expanded.height <= output.1 + 1e-3);
                if edge.is_horizontal() {
                    assert!(expanded.height >= base.height + bleed_px - 1e-3);
                } else {
                    assert!(expanded.width >= base.width + bleed_px - 1e-3);
                }

                // Origin must agree with `bar_surface_origin_with_bleed`.
                let (ox, oy) =
                    bar_surface_origin_with_bleed(edge, thickness, margins, output, bleed_px);
                assert!(
                    (expanded.x - ox).abs() < 1e-3 && (expanded.y - oy).abs() < 1e-3,
                    "edge={edge:?} floating={floating}: expanded=({},{}) origin=({ox},{oy})",
                    expanded.x,
                    expanded.y
                );
            }
        }
    }
}
