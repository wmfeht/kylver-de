// SPDX-License-Identifier: MIT

use std::num::NonZeroU64;

use kylver_core::OutputId;

use super::KylverState;
use crate::output_registry::ManagedOutput;

pub(super) const SIZE: [f32; 2] = [112.0, 36.0];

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
    epoch: u64,
    complete: bool,
    occluded: bool,
}

impl KylverState {
    pub(crate) fn set_broker_activity(&mut self, active: bool) {
        if self.broker_activity != active {
            self.broker_activity = active;
            self.invalidate_broker_badge();
        }
    }

    pub(crate) fn set_broker_badge_occluded(&mut self, hidden: bool) {
        if self.broker_badge.occluded != hidden {
            self.broker_badge.occluded = hidden;
            self.invalidate_broker_badge();
        }
    }

    pub(crate) fn invalidate_broker_badge(&mut self) {
        self.broker_badge.epoch = self.broker_badge.epoch.wrapping_add(1);
        self.broker_badge.complete = false;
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
