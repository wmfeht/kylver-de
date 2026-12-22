// SPDX-License-Identifier: MIT

use std::num::NonZeroU64;

use kylver_core::OutputId;

use super::KylverState;

#[derive(Default)]
pub(super) struct Presentation {
    epoch: u64,
    complete: bool,
}

impl KylverState {
    pub(crate) fn set_broker_activity(&mut self, active: bool) {
        if self.broker_activity != active {
            self.broker_activity = active;
            self.invalidate_broker_badge();
        }
    }

    pub(crate) fn invalidate_broker_badge(&mut self) {
        self.broker_badge.epoch = self.broker_badge.epoch.wrapping_add(1);
        self.broker_badge.complete = false;
    }

    pub(crate) fn broker_badge_epoch(&self) -> Option<NonZeroU64> {
        if !self.broker_activity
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
                    output.pending_change.is_none() && presented(output.id) == Some(epoch)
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
