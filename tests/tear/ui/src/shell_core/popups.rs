// SPDX-License-Identifier: MIT

use super::ShellCoreAction;
use super::{ShellCoreApp, bar_rect};
use kylver_shell_core::{
    BackdropClickOutcome, BarEdge, BarHitTarget, BarSection, BarWidgetAnchor, KeyboardMode,
    KeyboardPanelSpec, PopoutKind, PopoutTransition, PopupCardSpec,
};
use std::time::Duration;

struct BarOwner {
    owner_id: String,
    section: u8,
    mon_gid: Option<u32>,
}

pub(super) fn section_from_u8(v: u8) -> BarSection {
    match v % 5 {
        0 => BarSection::Left,
        1 => BarSection::CenterBegin,
        2 => BarSection::Center,
        3 => BarSection::CenterEnd,
        _ => BarSection::Right,
    }
}

impl ShellCoreApp {
    pub(super) fn apply_popup(&mut self, action: ShellCoreAction) {
        use ShellCoreAction::*;
        match action {
            RegisterBarTarget {
                owner_id,
                section,
                order,
                x,
                has_panel,
                mon_gid,
            } => {
                self.register_target(BarHitTarget {
                    owner_id,
                    section: section_from_u8(section),
                    order,
                    rect: bar_rect(x),
                    monitor_global_id: mon_gid,
                    has_panel,
                });
            }
            ClearBarTargets(gid) => self.clear_targets(gid),
            RequestPopupCard {
                owner_id,
                section,
                mon_gid,
                toggle_if_same,
            } => self.request_card(
                BarOwner {
                    owner_id,
                    section,
                    mon_gid,
                },
                toggle_if_same,
            ),
            RequestKeyboardPanel {
                owner_id,
                section,
                mon_gid,
                prime_ms,
                toggle_if_same,
            } => self.request_keyboard(
                BarOwner {
                    owner_id,
                    section,
                    mon_gid,
                },
                prime_ms,
                toggle_if_same,
            ),
            AdvanceFocusPrime(ms) => self.advance_focus(ms),
            BackdropClick { x, y } => self.backdrop_click(x, y),
            CyclePanel(forward) => self.cycle_panel(forward),
            DismissPopout => {
                let _ = self.popups.dismiss();
            }
            DismissIfOwner(owner) => {
                let _ = self.popups.dismiss_if_owner(&owner);
            }
            DismissForMonitor(gid) => {
                let _ = self.popups.dismiss_for_monitor(gid);
            }
            _ => unreachable!("expected popup action"),
        }
    }

    fn register_target(&mut self, target: BarHitTarget) {
        self.popups.register_bar_target(target.clone());
        let BarHitTarget {
            owner_id,
            section,
            order,
            rect,
            monitor_global_id: mon_gid,
            has_panel,
        } = target;
        self.anchors.record(BarWidgetAnchor {
            owner_id,
            monitor_name: mon_gid.map_or_else(|| "primary".to_owned(), |g| format!("DP-{g}")),
            monitor_global_id: mon_gid,
            section,
            order,
            rect,
            has_panel,
        });
    }

    fn clear_targets(&mut self, mon_gid: Option<u32>) {
        self.popups.clear_bar_targets_for_monitor(mon_gid);
        if let Some(g) = mon_gid {
            self.anchors.clear_monitor_global_id(g);
        }
    }

    fn request_card(
        &mut self,
        BarOwner {
            owner_id,
            section,
            mon_gid,
        }: BarOwner,
        toggle_if_same: bool,
    ) {
        let prev_owner = self.popups.active_popout_owner().map(str::to_owned);
        let spec = PopupCardSpec {
            panel_id: format!("popup:{owner_id}"),
            owner_id: owner_id.clone(),
            section: section_from_u8(section),
            anchor_rect: bar_rect(500.0),
            size: (300.0, 240.0),
            max_height: None,
            bar_edge: BarEdge::Top,
            bar_thickness: 30.0,
            gaps_out: 8.0,
            monitor_size: (1920.0, 1080.0),
            monitor_global_id: mon_gid,
            outside_click_dismiss: true,
        };
        let tr = self
            .popups
            .request_popout(PopoutKind::Card(spec), toggle_if_same, self.now);
        if !toggle_if_same || prev_owner.as_deref() != Some(owner_id.as_str()) {
            return;
        }
        if !matches!(tr, PopoutTransition::ToggledOff { .. }) || self.popups.active().is_some() {
            self.invariant_err = Some((
                "popup-toggle-off".to_owned(),
                format!("expected ToggledOff for {owner_id}, got {tr:?}"),
            ));
        }
    }

    fn request_keyboard(
        &mut self,
        BarOwner {
            owner_id,
            section,
            mon_gid,
        }: BarOwner,
        prime_ms: u64,
        toggle_if_same: bool,
    ) {
        let spec = KeyboardPanelSpec {
            panel_id: format!("panel:{owner_id}"),
            owner_id,
            section: section_from_u8(section),
            anchor_rect: bar_rect(1600.0),
            card_size: (320.0, 360.0),
            bar_edge: BarEdge::Top,
            bar_thickness: 30.0,
            gaps_out: 8.0,
            monitor_size: (1920.0, 1080.0),
            monitor_global_id: mon_gid,
            focus_prime_duration: Duration::from_millis(prime_ms),
        };
        let _ =
            self.popups
                .request_popout(PopoutKind::KeyboardPanel(spec), toggle_if_same, self.now);
    }

    fn advance_focus(&mut self, ms: u64) {
        self.now += Duration::from_millis(ms);
        let before_mode = self.popups.active().map(|a| a.active_keyboard_mode());
        let transitioned = self.popups.advance_focus_prime(self.now);
        let after_mode = self.popups.active().map(|a| a.active_keyboard_mode());
        if transitioned && after_mode != Some(KeyboardMode::OnDemand) {
            self.invariant_err = Some((
                "focus-prime-transitions-ondemand".to_owned(),
                format!("advance_focus_prime returned true but mode is {after_mode:?}"),
            ));
        }
        if before_mode == Some(KeyboardMode::OnDemand)
            && after_mode == Some(KeyboardMode::Exclusive)
        {
            self.invariant_err = Some((
                "focus-prime-no-revert".to_owned(),
                "focus prime reverted from OnDemand to Exclusive".to_owned(),
            ));
        }
    }

    fn backdrop_click(&mut self, x: f32, y: f32) {
        let outcome = self.popups.handle_backdrop_click(x, y);
        if let Some(rect) = self.popups.active_rect() {
            if rect.contains(x, y) && outcome != BackdropClickOutcome::InsideCard {
                self.invariant_err = Some((
                    "backdrop-inside-card".to_owned(),
                    format!("click ({x},{y}) inside {rect:?} returned {outcome:?}"),
                ));
            }
        } else if outcome != BackdropClickOutcome::Dismiss {
            self.invariant_err = Some((
                "backdrop-inactive-dismiss".to_owned(),
                format!("inactive popup backdrop click returned {outcome:?}"),
            ));
        }
    }

    fn cycle_panel(&mut self, forward: bool) {
        if let Some(next) = self.popups.cycle_same_section_panel(forward)
            && Some(next.owner_id.as_str()) == self.popups.active_popout_owner()
        {
            self.invariant_err = Some((
                "cycle-panel-advances".to_owned(),
                format!(
                    "cycle_same_section_panel returned same owner {}",
                    next.owner_id
                ),
            ));
        }
    }
}
