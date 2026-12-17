// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use super::{BarEdge, BarGeometry, BarSection, KeyboardMode, LogicalRect};

/// Duration for which a newly opened [`KeyboardPanelSpec`] primes keyboard focus with
/// [`KeyboardMode::Exclusive`] before relaxing to [`KeyboardMode::OnDemand`].
pub const FOCUS_PRIME_DURATION: Duration = Duration::from_millis(75);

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
    /// Clearance from the output edge, including the bar's outer floating margin.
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
        BarGeometry::new(self.bar_edge, self.bar_thickness, self.monitor_size).popup_rect(
            self.anchor_rect,
            self.size,
            self.gaps_out,
        )
    }
}

impl super::PopupCoordinator {
    /// Keep hit testing and rendering on the same live output, even after the
    /// global Luau panel moves or the bar's edge or reservation changes.
    pub fn refresh_luau_panel(
        &mut self,
        ctx: &crate::SurfaceContext,
        anchors: &super::BarAnchorRegistry,
    ) -> Option<&ActivePopout> {
        let active = self.active.as_mut()?;
        if let PopoutKind::Card(card) = &mut active.kind {
            // A configure can arrive before the output registry is populated.
            // Zero is the host's unknown-output sentinel, never a Wayland ID.
            let configured = ctx
                .output
                .as_ref()
                .map(|o| o.global_name)
                .filter(|&id| id != 0);
            if let (Some(old), Some(new)) = (card.monitor_global_id, configured)
                && old != new
            {
                card.anchor_rect = LogicalRect::default();
            }
            anchors.update_luau_panel(card, ctx);
            card.monitor_global_id = configured.or(card.monitor_global_id);
        }
        Some(active)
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
    /// Clearance from the output edge, including the bar's outer floating margin.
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
        BarGeometry::new(self.bar_edge, self.bar_thickness, self.monitor_size).popup_rect(
            self.anchor_rect,
            self.card_size,
            self.gaps_out,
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

/// Unified descriptor for an active anchored popout managed by [`super::PopupCoordinator`].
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

    /// Returns the host bar edge, clearance, and output logical size.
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

/// State tracked for the single active popup/panel in [`super::PopupCoordinator`].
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
    pub(super) fn matches_content(&self, owner: &str, content: Option<&str>) -> bool {
        self.kind.owner_id() == owner && self.content_panel_id.as_deref() == content
    }

    /// Returns the active [`KeyboardMode`] for this popout.
    #[must_use]
    pub const fn active_keyboard_mode(&self) -> KeyboardMode {
        match self.focus_phase {
            FocusPrimePhase::PrimingExclusive { .. } => KeyboardMode::Exclusive,
            FocusPrimePhase::OnDemand | FocusPrimePhase::NotApplicable => KeyboardMode::OnDemand,
        }
    }
}

/// Transition returned by [`super::PopupCoordinator::request_popout`].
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

pub(super) fn build_active_popout(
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
