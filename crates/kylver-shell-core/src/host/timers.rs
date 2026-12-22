// SPDX-License-Identifier: MIT

//! Schedule key repeat, tooltip reveal and hover watchdog deadlines.

use std::time::{Duration, Instant};

use rune::KeyEvent;

use super::HostRuntime;
use super::panels::guard_panel_call;
use super::transport::HostTransport;

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn next_timeout(&self, now: Instant) -> Option<Duration> {
        let mut earliest: Option<Instant> = None;
        if let Some(held) = &self.held_repeat {
            earliest = Some(held.next_fire);
        }
        if let Some(request) = &self.observation {
            earliest = Some(earliest.map_or(request.deadline, |t| t.min(request.deadline)));
        }
        if let Some(request) = &self.panel_consent {
            let check = request.next_check(now);
            earliest = Some(earliest.map_or(check, |t| t.min(check)));
        }
        if let Some(tt_deadline) = self.tooltips.next_deadline() {
            earliest = Some(earliest.map_or(tt_deadline, |prev| prev.min(tt_deadline)));
        }
        earliest.map(|deadline| deadline.saturating_duration_since(now))
    }

    pub(super) fn tick_timers(&mut self, now: Instant) {
        self.tick_timers_at(now);
    }

    pub(super) fn tick_timers_at(&mut self, now: Instant) {
        self.observation.take_if(|r| now >= r.deadline);
        self.tick_panel_consent(now);
        self.repeat_key(now);
        self.tick_tooltip(now);
    }

    fn repeat_key(&mut self, now: Instant) {
        let Some(held) = self
            .held_repeat
            .as_mut()
            .filter(|held| now >= held.next_fire)
        else {
            return;
        };
        let repeat_info = self.wayland.repeat_info();
        if repeat_info.rate_hz <= 0 {
            self.held_repeat = None;
            return;
        }
        let surface_key = held.surface_key.clone();
        let ev = held.event.clone();
        let target_panel_id = self
            .wayland
            .panel_id_for_surface(&surface_key)
            .map(str::to_owned);
        let target_alive = target_panel_id
            .as_deref()
            .and_then(|id| self.panels.get(id))
            .is_some_and(|panel| panel.driver.is_visible());

        if target_alive && let Some(panel_id) = target_panel_id {
            let interval = Duration::from_secs_f64(1.0 / (repeat_info.rate_hz as f64));
            held.next_fire = now + interval;
            self.fire_repeat(&panel_id, ev);
        } else {
            self.held_repeat = None;
        }
    }

    fn fire_repeat(&mut self, panel_id: &str, ev: KeyEvent) {
        let panicked = if let Some(panel) = self.panels.get_mut(panel_id) {
            guard_panel_call(panel_id, "on_key(repeat)", || {
                let _ = panel.driver.on_key(ev, true, true, &self.dispatcher);
            })
            .is_none()
        } else {
            false
        };
        if panicked {
            self.held_repeat = None;
            self.recover_from_panel_panic(panel_id);
        }
    }

    fn heartbeat(&self, now: Instant, hover_alive: bool) {
        if hover_alive && let Some(req) = self.tooltips.visible_request() {
            self.tooltips.hover_heartbeat(&req.owner_id, now);
        }
    }

    fn tick_tooltip(&mut self, now: Instant) {
        let hover_alive = self.is_tooltip_hover_alive();
        let has_active_tooltip = self.tooltips.pending_or_visible_request().is_some();
        let lost_source = has_active_tooltip && self.tooltip_source_panel_id.is_some();
        if self.tooltips.is_visible() {
            self.heartbeat(now, hover_alive);
            let cmd = self.tooltips.watchdog_tick(now, hover_alive);
            self.apply_tooltip_command(cmd);
        } else if lost_source && !hover_alive {
            let cmd = self.tooltips.watchdog_tick(now, false);
            self.apply_tooltip_command(cmd);
        } else if let Some(tt_deadline) = self.tooltips.next_deadline()
            && now >= tt_deadline
        {
            let cmd = self.tooltips.tick(now);
            self.apply_tooltip_command(cmd);
        }
    }
}
