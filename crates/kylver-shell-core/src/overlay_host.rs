// SPDX-License-Identifier: MIT

mod anchors;
mod bar;
mod bleed;
mod popout;
mod rect;
#[cfg(test)]
mod tests;
mod tooltip_layout;
mod tooltip_state;
mod tooltip_view;
mod typography;

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

pub use anchors::{BarAnchorRegistry, BarSection, BarWidgetAnchor};
use bar::BarGeometry;
pub use bleed::{
    BarBleedInsets, bar_chrome_local_rect, compute_bar_bleed_insets, expand_bar_rect_with_bleed,
};
use popout::build_active_popout;
pub use popout::{
    ActivePopout, BackdropClickOutcome, BarHitTarget, FOCUS_PRIME_DURATION, FocusPrimePhase,
    KeyboardPanelSpec, PopoutKind, PopoutTransition, PopupCardSpec,
};
pub use rect::LogicalRect;
pub use tooltip_layout::{
    TOOLTIP_OFFSET_PX, compute_panel_tooltip_rect, compute_request_tooltip_rect,
};
pub use tooltip_state::{
    TOOLTIP_INITIAL_DELAY, TOOLTIP_WARM_WINDOW, TOOLTIP_WATCHDOG_INTERVAL, TooltipCommand,
    TooltipPhase, TooltipRequest, TooltipStateMachine,
};
pub use tooltip_view::TooltipSnapshot;
pub use typography::{
    TOOLTIP_BORDER_WIDTH, TOOLTIP_FONT_SIZE, TOOLTIP_LINE_HEIGHT, TOOLTIP_MAX_HEIGHT,
    TOOLTIP_MAX_WIDTH, TOOLTIP_MIN_HEIGHT, TOOLTIP_MIN_WIDTH, TOOLTIP_PAD_X, TOOLTIP_PAD_Y,
    TooltipStyle, clamp_tooltip_font_scale, estimate_tooltip_size,
    estimate_tooltip_size_with_style, normalize_tooltip_text, tooltip_text_style,
};

use crate::surface::{BarEdge, KeyboardMode, OutputInfo};

// Floating Tooltip State Machine & Coordinator

#[must_use]
pub fn compute_tooltip_rect(
    anchor_rect: LogicalRect,
    tooltip_size: (f32, f32),
    bar_edge: BarEdge,
    monitor_size: (f32, f32),
    offset: f32,
) -> LogicalRect {
    tooltip_layout::TooltipBounds::new(anchor_rect, tooltip_size, monitor_size, offset)
        .at_edge(bar_edge)
}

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
    #[must_use]
    pub fn new() -> Self {
        Self {
            machine: Mutex::new(TooltipStateMachine::new()),
            last_geometry: Mutex::new(None),
            style: Mutex::new(TooltipStyle::default()),
        }
    }

    fn state(&self) -> MutexGuard<'_, TooltipStateMachine> {
        self.machine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn transition(
        &self,
        event: impl FnOnce(&mut TooltipStateMachine) -> TooltipCommand,
    ) -> TooltipCommand {
        let cmd = event(&mut self.state());
        self.apply_geometry(&cmd);
        cmd
    }

    #[must_use]
    pub fn pending_or_visible_request(&self) -> Option<TooltipRequest> {
        match self.state().phase() {
            TooltipPhase::Pending { request, .. } | TooltipPhase::Visible { request, .. } => {
                Some(request.clone())
            }
            TooltipPhase::Idle | TooltipPhase::Cooldown { .. } => None,
        }
    }

    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.state().is_visible()
    }

    #[must_use]
    pub fn visible_request(&self) -> Option<TooltipRequest> {
        self.state().visible_request().cloned()
    }

    #[must_use]
    pub fn next_deadline(&self) -> Option<Instant> {
        self.state().next_deadline()
    }

    pub fn hover_enter(&self, request: TooltipRequest, now: Instant) -> TooltipCommand {
        self.transition(|state| state.on_hover_enter(request, now))
    }

    pub fn hover_heartbeat(&self, owner_id: &str, now: Instant) {
        self.state().on_hover_heartbeat(owner_id, now);
    }

    pub fn hover_leave(&self, owner_id: &str, now: Instant) -> TooltipCommand {
        self.transition(|state| state.on_hover_leave(owner_id, now))
    }

    pub fn tick(&self, now: Instant) -> TooltipCommand {
        self.transition(|state| state.tick(now))
    }

    pub fn watchdog_tick(&self, now: Instant, hover_alive: bool) -> TooltipCommand {
        self.transition(|state| state.watchdog_tick(now, hover_alive))
    }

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
        let (changed, cmd) = self.state().sync_active_text(
            |request| request.matches_surface(monitor_global_id, is_panel),
            updates,
            now,
        );
        if changed {
            self.apply_geometry(&cmd);
        }
        (changed, cmd)
    }

    pub fn dismiss(&self, now: Instant, preserve_warm: bool) -> TooltipCommand {
        self.transition(|state| state.dismiss(now, preserve_warm))
    }
}

// Anchored PopupCard, KeyboardPanel & PopupCoordinator

#[must_use]
pub fn bar_surface_origin(
    edge: BarEdge,
    bar_thickness: f32,
    floating_margins: Option<(f32, f32)>,
    monitor_size: (f32, f32),
) -> (f32, f32) {
    bar_surface_origin_with_bleed(edge, bar_thickness, floating_margins, monitor_size, 0.0)
}

#[must_use]
pub fn bar_surface_origin_with_bleed(
    edge: BarEdge,
    bar_thickness: f32,
    floating_margins: Option<(f32, f32)>,
    monitor_size: (f32, f32),
    shadow_bleed: f32,
) -> (f32, f32) {
    BarGeometry::new(edge, bar_thickness, monitor_size).origin(floating_margins, shadow_bleed)
}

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

#[must_use]
pub fn fallback_anchor_for_section(
    section: BarSection,
    bar_edge: BarEdge,
    bar_thickness: f32,
    floating_margins: Option<(f32, f32)>,
    gaps_out: f32,
    monitor_size: (f32, f32),
) -> LogicalRect {
    BarGeometry::new(bar_edge, bar_thickness, monitor_size).fallback_anchor(
        section,
        floating_margins,
        gaps_out,
    )
}

#[must_use]
pub fn compute_popup_rect(
    anchor_rect: LogicalRect,
    popup_size: (f32, f32),
    bar_edge: BarEdge,
    bar_thickness: f32,
    gaps_out: f32,
    monitor_size: (f32, f32),
) -> LogicalRect {
    BarGeometry::new(bar_edge, bar_thickness, monitor_size).popup_rect(
        anchor_rect,
        popup_size,
        gaps_out,
    )
}

#[derive(Clone, Debug, Default)]
pub struct PopupCoordinator {
    active: Option<ActivePopout>,
    return_popout: Option<Box<ActivePopout>>,
    bar_targets: Vec<BarHitTarget>,
}

impl PopupCoordinator {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub const fn active(&self) -> Option<&ActivePopout> {
        self.active.as_ref()
    }

    #[must_use]
    pub fn active_rect(&self) -> Option<LogicalRect> {
        self.active.as_ref().map(|a| a.kind.card_rect())
    }

    #[must_use]
    pub fn active_popout_owner(&self) -> Option<&str> {
        self.active.as_ref().map(|a| a.kind.owner_id())
    }

    #[must_use]
    pub fn active_content_panel_id(&self) -> Option<&str> {
        self.active
            .as_ref()
            .and_then(|a| a.content_panel_id.as_deref())
    }

    #[must_use]
    pub fn active_popout_identity(&self) -> Option<(String, Option<String>)> {
        self.active
            .as_ref()
            .map(|a| (a.kind.owner_id().to_owned(), a.content_panel_id.clone()))
    }

    #[must_use]
    pub fn return_popout_owner(&self) -> Option<&str> {
        self.return_popout.as_ref().map(|prev| prev.kind.owner_id())
    }

    pub fn replace_with_return(
        &mut self,
        kind: PopoutKind,
        content_panel_id: Option<String>,
        now: Instant,
    ) -> PopoutTransition {
        let normalized_content = content_panel_id
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty() && id != kind.owner_id());
        let active = build_active_popout(kind, normalized_content, now);
        let prev = self.active.replace(active.clone());
        self.return_popout = prev.as_ref().map(|p| Box::new(p.clone()));
        match prev {
            Some(previous) => PopoutTransition::Replaced {
                previous_owner: previous.kind.owner_id().to_owned(),
                active,
            },
            None => PopoutTransition::Opened { active },
        }
    }

    pub fn pop_return_popout(&mut self) -> Option<ActivePopout> {
        let restored = *self.return_popout.take()?;
        self.active = Some(restored.clone());
        Some(restored)
    }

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

    pub fn request_popout(
        &mut self,
        kind: PopoutKind,
        toggle_if_same: bool,
        now: Instant,
    ) -> PopoutTransition {
        self.request_popout_with_content_id(kind, None, toggle_if_same, now)
    }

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
            if toggle_if_same && prev.matches_content(&next_owner, normalized_content.as_deref()) {
                self.return_popout = None;
                return PopoutTransition::ToggledOff {
                    previous_owner: prev_owner,
                };
            }
            if prev_owner != next_owner {
                self.return_popout = None;
            }
            let active = build_active_popout(kind, normalized_content, now);
            self.active = Some(active.clone());
            return PopoutTransition::Replaced {
                previous_owner: prev_owner,
                active,
            };
        }

        self.return_popout = None;
        let active = build_active_popout(kind, normalized_content, now);
        self.active = Some(active.clone());
        PopoutTransition::Opened { active }
    }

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

    pub fn dismiss(&mut self) -> Option<ActivePopout> {
        self.return_popout = None;
        self.active.take()
    }

    pub fn dismiss_if_owner(&mut self, owner_id: &str) -> bool {
        if self.active_popout_owner() == Some(owner_id) {
            self.return_popout = None;
            self.active = None;
            true
        } else {
            false
        }
    }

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
            self.return_popout = None;
            self.active = None;
            true
        } else {
            false
        }
    }

    pub fn dismiss_for_monitor(&mut self, monitor_global_id: u32) -> Option<ActivePopout> {
        if self
            .active
            .as_ref()
            .is_some_and(|a| a.kind.monitor_global_id() == Some(monitor_global_id))
        {
            self.return_popout = None;
            self.active.take()
        } else {
            None
        }
    }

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

    pub fn register_bar_target(&mut self, target: BarHitTarget) {
        if let Some(existing) = self.bar_targets.iter_mut().find(|t| {
            t.owner_id == target.owner_id && t.monitor_global_id == target.monitor_global_id
        }) {
            *existing = target;
        } else {
            self.bar_targets.push(target);
        }
    }

    pub fn clear_bar_targets_for_monitor(&mut self, monitor_global_id: Option<u32>) {
        self.bar_targets
            .retain(|t| t.monitor_global_id != monitor_global_id);
    }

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
