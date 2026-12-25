// SPDX-License-Identifier: MIT

#[cfg(debug_assertions)]
mod drm;

use std::num::NonZeroU64;

use kylver_core::{OutputId, Rect};
use kylver_protocol::wayland::server::kylver_shell_manager_v1::PanelRole;
use smithay::utils::{Logical, Point};

use super::{KylverState, surface_outputs::rects_overlap};
use crate::output_registry::ManagedOutput;

const MARGIN: f32 = 8.0;
const SIZE: [f32; 2] = [112.0, 36.0];

fn fits(output: &ManagedOutput) -> bool {
    let info = &output.info;
    let (width, height) = match info.transform % 4 {
        1 | 3 => (info.height, info.width),
        _ => (info.width, info.height),
    };
    let logical = output.logical_rect;
    logical.width.min(width as f32) >= SIZE[0] && logical.height.min(height as f32) >= SIZE[1]
}

#[derive(Default)]
pub(super) struct Presentation {
    #[cfg(debug_assertions)]
    pub(super) inspection: bool,
    pub(super) focus_epoch: u64,
    epoch: u64,
    complete: bool,
    occluded: bool,
    #[cfg(debug_assertions)]
    drm: Option<drm::Receipt>,
}

impl KylverState {
    pub(crate) fn broker_badge_rect(&self, output: OutputId, [width, height]: [f32; 2]) -> Rect {
        let scale = 1.0_f32.min(width / SIZE[0]).min(height / SIZE[1]);
        let w = SIZE[0] * scale;
        let h = SIZE[1] * scale;
        let x = ((width - w) * 0.5).floor().max(0.0);
        let max_y = (height - h).max(0.0);
        let mut badge = Rect::new(x, MARGIN.min(max_y), w, h);
        for panel in self
            .shell
            .panels()
            .filter(|p| p.visible && p.role == PanelRole::Bar)
        {
            if self.panel_output(panel).is_none_or(|out| out.id != output) {
                continue;
            }
            let g = panel.geometry;
            let bar = Rect::new(g.x as f32, g.y as f32, g.width as f32, g.height as f32);
            let bottom = bar.y + bar.height;
            if rects_overlap(badge, bar) && bottom <= max_y {
                badge.y = (bottom + MARGIN).min(max_y);
            }
        }
        badge
    }

    pub(crate) fn broker_badge_contains(&self, position: Point<f64, Logical>) -> bool {
        if !self.broker_activity || !self.core.is_dpms_on() || self.capture_blocked() {
            return false;
        }
        let Some(output) = self.output_at_point(position) else {
            return false;
        };
        let rect = output.logical_rect;
        self.broker_badge_rect(output.id, [rect.width, rect.height])
            .contains(
                (position.x - f64::from(rect.x)) as f32,
                (position.y - f64::from(rect.y)) as f32,
            )
    }

    #[cfg(debug_assertions)]
    pub(crate) fn show_inspection_badge(&mut self) {
        self.set_broker_activity(true);
        self.broker_badge.inspection = true;
    }

    pub(crate) fn set_broker_activity(&mut self, active: bool) {
        if self.broker_activity != active {
            self.broker_activity = active;
            self.invalidate_broker_badge();
            self.refresh_overview_hover_from_pointer();
        }
    }

    pub(crate) fn set_broker_badge_occluded(&mut self, hidden: bool) {
        if self.broker_badge.occluded != hidden {
            self.broker_badge.occluded = hidden;
            self.invalidate_broker_badge();
            self.refresh_overview_hover_from_pointer();
        }
    }

    pub(crate) fn invalidate_broker_badge(&mut self) {
        self.broker_badge.epoch = self.broker_badge.epoch.wrapping_add(1);
        self.broker_badge.complete = false;
        #[cfg(debug_assertions)]
        {
            self.broker_badge.inspection = false;
        }
    }

    pub(crate) fn broker_badge_epoch(&self) -> Option<NonZeroU64> {
        if !self.broker_activity
            || self.broker_badge.occluded
            || self.headless_mode
            || self.capture_blocked()
            || !self.core.is_dpms_on()
            || self.pending_dpms_apply.is_some()
        {
            return None;
        }
        NonZeroU64::new(self.broker_badge.epoch)
    }

    pub(crate) fn record_broker_badge_frames(
        &mut self,
        presented: impl Fn(OutputId) -> Option<NonZeroU64>,
    ) {
        let was_visible = self.broker_badge.complete;
        self.broker_badge.complete = self.broker_badge_epoch().is_some_and(|epoch| {
            let mut enabled = self
                .outputs
                .iter()
                .filter(|output| output.enabled)
                .peekable();
            enabled.peek().is_some()
                && enabled.all(|output| {
                    output.is_independent()
                        && output.pending_change.is_none()
                        && fits(output)
                        && presented(output.id) == Some(epoch)
                })
        });
        if !was_visible && self.broker_badge_presented() {
            tracing::info!("STOP badge presented on all enabled outputs");
        }
    }

    pub(crate) fn broker_badge_presented(&self) -> bool {
        self.broker_badge.complete && self.broker_badge_epoch().is_some()
    }
}
