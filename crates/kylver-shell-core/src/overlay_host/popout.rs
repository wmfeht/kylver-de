// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use super::{BarEdge, BarGeometry, BarSection, KeyboardMode, LogicalRect};

pub const FOCUS_PRIME_DURATION: Duration = Duration::from_millis(75);

#[derive(Clone, Debug, PartialEq)]
pub struct PopupCardSpec {
    pub owner_id: String,
    pub panel_id: String,
    pub section: BarSection,
    pub anchor_rect: LogicalRect,
    pub size: (f32, f32),
    pub max_height: Option<f32>,
    pub bar_edge: BarEdge,
    pub bar_thickness: f32,
    pub gaps_out: f32,
    pub monitor_size: (f32, f32),
    pub monitor_global_id: Option<u32>,
    pub outside_click_dismiss: bool,
}

impl PopupCardSpec {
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

#[derive(Clone, Debug, PartialEq)]
pub struct KeyboardPanelSpec {
    pub owner_id: String,
    pub panel_id: String,
    pub section: BarSection,
    pub anchor_rect: LogicalRect,
    pub card_size: (f32, f32),
    pub bar_edge: BarEdge,
    pub bar_thickness: f32,
    pub gaps_out: f32,
    pub monitor_size: (f32, f32),
    pub monitor_global_id: Option<u32>,
    pub focus_prime_duration: Duration,
}

impl KeyboardPanelSpec {
    #[must_use]
    pub fn card_rect(&self) -> LogicalRect {
        BarGeometry::new(self.bar_edge, self.bar_thickness, self.monitor_size).popup_rect(
            self.anchor_rect,
            self.card_size,
            self.gaps_out,
        )
    }

    #[must_use]
    pub fn keyboard_mode_at(&self, opened_at: Instant, now: Instant) -> KeyboardMode {
        if now.saturating_duration_since(opened_at) < self.focus_prime_duration {
            KeyboardMode::Exclusive
        } else {
            KeyboardMode::OnDemand
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum PopoutKind {
    Card(PopupCardSpec),
    KeyboardPanel(KeyboardPanelSpec),
}

impl PopoutKind {
    #[must_use]
    pub fn owner_id(&self) -> &str {
        match self {
            Self::Card(c) => &c.owner_id,
            Self::KeyboardPanel(p) => &p.owner_id,
        }
    }

    #[must_use]
    pub const fn section(&self) -> BarSection {
        match self {
            Self::Card(c) => c.section,
            Self::KeyboardPanel(p) => p.section,
        }
    }

    #[must_use]
    pub const fn monitor_global_id(&self) -> Option<u32> {
        match self {
            Self::Card(c) => c.monitor_global_id,
            Self::KeyboardPanel(p) => p.monitor_global_id,
        }
    }

    #[must_use]
    pub fn card_rect(&self) -> LogicalRect {
        match self {
            Self::Card(c) => c.resolved_rect(),
            Self::KeyboardPanel(p) => p.card_rect(),
        }
    }

    #[must_use]
    pub const fn bar_geometry(&self) -> (BarEdge, f32, (f32, f32)) {
        match self {
            Self::Card(c) => (c.bar_edge, c.bar_thickness, c.monitor_size),
            Self::KeyboardPanel(p) => (p.bar_edge, p.bar_thickness, p.monitor_size),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusPrimePhase {
    PrimingExclusive { until: Instant },
    OnDemand,
    NotApplicable,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActivePopout {
    pub kind: PopoutKind,
    pub content_panel_id: Option<String>,
    pub opened_at: Instant,
    pub focus_phase: FocusPrimePhase,
}

impl ActivePopout {
    pub(super) fn matches_content(&self, owner: &str, content: Option<&str>) -> bool {
        self.kind.owner_id() == owner && self.content_panel_id.as_deref() == content
    }

    #[must_use]
    pub const fn active_keyboard_mode(&self) -> KeyboardMode {
        match self.focus_phase {
            FocusPrimePhase::PrimingExclusive { .. } => KeyboardMode::Exclusive,
            FocusPrimePhase::OnDemand | FocusPrimePhase::NotApplicable => KeyboardMode::OnDemand,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum PopoutTransition {
    Opened {
        active: ActivePopout,
    },
    Replaced {
        previous_owner: String,
        active: ActivePopout,
    },
    ToggledOff {
        previous_owner: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct BarHitTarget {
    pub owner_id: String,
    pub section: BarSection,
    pub order: usize,
    pub rect: LogicalRect,
    pub monitor_global_id: Option<u32>,
    pub has_panel: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum BackdropClickOutcome {
    InsideCard,
    ForwardToBarWidget {
        target_owner_id: String,
        target_rect: LogicalRect,
        point: (f32, f32),
    },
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
