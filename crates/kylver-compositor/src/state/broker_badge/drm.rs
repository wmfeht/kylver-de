// SPDX-License-Identifier: MIT

use std::num::NonZeroU64;

use kylver_core::OutputId;
use serde::Serialize;
use serde_json::{Value, json};

use super::{KylverState, ManagedOutput};

#[derive(PartialEq, Serialize)]
struct Display {
    id: OutputId,
    name: String,
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    scale_120: u32,
    transform: u8,
}

impl Display {
    fn from_output(output: &ManagedOutput) -> Option<Self> {
        let info = &output.info;
        (output.is_independent() && output.pending_change.is_none()).then(|| Self {
            id: output.id,
            name: info.name.clone(),
            width: info.width,
            height: info.height,
            x: info.x,
            y: info.y,
            scale_120: info.scale_120,
            transform: info.transform,
        })
    }
}

pub(super) struct Receipt {
    epoch: NonZeroU64,
    outputs: Vec<Display>,
}

impl Receipt {
    fn event(&self, event: &str) -> Value {
        json!({"event": event, "epoch": self.epoch, "outputs": self.outputs})
    }

    fn click(&self, id: OutputId) -> Option<Value> {
        self.outputs
            .iter()
            .any(|o| o.id == id)
            .then(|| json!({"event":"click","epoch":self.epoch,"id":id}))
    }
}

impl KylverState {
    fn drm_badge_outputs(&self) -> Option<Vec<Display>> {
        self.outputs
            .iter()
            .filter(|o| o.enabled)
            .map(Display::from_output)
            .collect()
    }

    pub(crate) fn record_drm_badge_presentation(&mut self) {
        if self.broker_badge.inspection
            && let Some(event) = self.drm_badge_presentation()
        {
            tracing::info!("PANEL_DRM {event}");
        }
    }

    pub(in crate::state) fn drm_badge_presentation(&mut self) -> Option<Value> {
        let epoch = self.broker_badge_epoch()?;
        if !self.broker_badge_presented()
            || self
                .broker_badge
                .drm
                .as_ref()
                .is_some_and(|r| r.epoch == epoch)
        {
            return None;
        }
        let outputs = self.drm_badge_outputs()?;
        let receipt = self.broker_badge.drm.insert(Receipt { epoch, outputs });
        Some(receipt.event("presented"))
    }

    pub(crate) fn record_drm_badge_click(&self) {
        if let Some(event) = self.drm_badge_click() {
            tracing::info!("PANEL_DRM {event}");
        }
    }

    pub(in crate::state) fn drm_badge_click(&self) -> Option<Value> {
        let receipt = self.broker_badge.drm.as_ref()?;
        if !self.broker_badge_presented() || self.broker_badge_epoch()? != receipt.epoch {
            return None;
        }
        receipt.click(self.output_at_point(self.pointer_location)?.id)
    }

    pub(crate) fn drm_badge_clear_epoch(&self) -> Option<NonZeroU64> {
        let epoch = self.broker_badge.drm.as_ref()?.epoch;
        // Stamp submissions only after deactivation, never after a subsequent invalidation.
        (!self.broker_activity && self.broker_badge.epoch == epoch.get().wrapping_add(1))
            .then_some(epoch)
    }

    pub(crate) fn record_drm_badge_clear(
        &mut self,
        cleared: impl Fn(OutputId) -> Option<NonZeroU64>,
    ) {
        if let Some(event) = self.drm_badge_clear(cleared) {
            tracing::info!("PANEL_DRM {event}");
        }
    }

    pub(in crate::state) fn drm_badge_clear(
        &mut self,
        cleared: impl Fn(OutputId) -> Option<NonZeroU64>,
    ) -> Option<Value> {
        let epoch = self.drm_badge_clear_epoch()?;
        let receipt = self.broker_badge.drm.as_ref()?;
        if !receipt.outputs.iter().all(|o| cleared(o.id) == Some(epoch)) {
            return None;
        }
        let receipt = self.broker_badge.drm.take()?;
        (receipt.outputs == self.drm_badge_outputs()?).then(|| receipt.event("cleared"))
    }
}
