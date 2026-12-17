// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use kylver_protocol::ipc::OutputSummary;

use super::{
    DISPLAY_REVERT_TIMEOUT_SECS, DisplayRevertPending, SettingsState, default_selected_display,
};
use crate::host::{DisplaysSnapshot, NightLightSettings};

impl SettingsState {
    /// Refreshes [`Self::displays`] from [`Self::host`], preserving staged draft edits if the user
    /// has unapplied changes in [`Self::display_draft_outputs`].
    pub fn refresh_displays(&mut self) {
        let had_unsaved_draft = self.display_draft_has_changes();
        self.displays = self.host.load_displays();
        self.reconcile_display_draft(had_unsaved_draft);
    }

    pub(super) fn poll_displays(&mut self) -> bool {
        let next = self.host.load_displays();
        if next == self.displays {
            return false;
        }
        let had_unsaved_draft = self.display_draft_has_changes();
        self.displays = next;
        self.reconcile_display_draft(had_unsaved_draft);
        true
    }

    fn reconcile_display_draft(&mut self, had_unsaved_draft: bool) {
        if !had_unsaved_draft || self.display_draft_outputs.is_empty() {
            self.display_draft_outputs = self.displays.outputs.clone();
        }
        if self
            .selected_display_connector
            .as_deref()
            .is_none_or(|name| !self.displays.outputs.iter().any(|o| o.name == name))
        {
            self.selected_display_connector = default_selected_display(&self.displays.outputs);
        }
    }

    // ── Displays & Color Page Mutations ───────────────────────────────────────

    /// Selects display `connector` for editing on the Displays & Color page.
    pub fn select_display(&mut self, connector: &str) {
        if self
            .display_draft_outputs
            .iter()
            .any(|o| o.name == connector)
            || self.displays.outputs.iter().any(|o| o.name == connector)
        {
            self.selected_display_connector = Some(connector.to_owned());
        }
    }

    /// Returns the currently selected display from [`Self::display_draft_outputs`].
    #[must_use]
    pub fn selected_display_draft(&self) -> Option<&OutputSummary> {
        let target = self.selected_display_connector.as_deref()?;
        self.display_draft_outputs
            .iter()
            .find(|o| o.name == target)
            .or_else(|| self.display_draft_outputs.first())
    }

    /// Returns the currently selected display from the live [`Self::displays`] snapshot.
    #[must_use]
    pub fn selected_display_live(&self) -> Option<&OutputSummary> {
        let target = self.selected_display_connector.as_deref()?;
        self.displays
            .outputs
            .iter()
            .find(|o| o.name == target)
            .or_else(|| self.displays.outputs.first())
    }

    /// Returns `true` when editable fields of [`Self::display_draft_outputs`] differ from live
    /// [`Self::displays`]` outputs` (ignoring runtime-only `vrr_active` telemetry).
    #[must_use]
    pub fn display_draft_has_changes(&self) -> bool {
        if self.display_draft_outputs.len() != self.displays.outputs.len() {
            return true;
        }
        self.display_draft_outputs
            .iter()
            .zip(&self.displays.outputs)
            .any(|(draft, live)| {
                let mut d = draft.clone();
                let mut l = live.clone();
                d.vrr_active = false;
                l.vrr_active = false;
                d != l
            })
    }

    /// Discards unapplied display draft edits, resetting [`Self::display_draft_outputs`] back to
    /// the live outputs snapshot.
    pub fn reset_display_draft(&mut self) {
        self.display_draft_outputs = self.displays.outputs.clone();
    }

    /// Mutates the staged [`OutputSummary`] draft for `connector` in place.
    pub fn update_display_draft(
        &mut self,
        connector: &str,
        mutate: impl FnOnce(&mut OutputSummary),
    ) {
        if let Some(output) = self
            .display_draft_outputs
            .iter_mut()
            .find(|o| o.name == connector)
        {
            mutate(output);
        }
    }

    /// Applies [`Self::display_draft_outputs`] via [`Self::host`] and arms a 15-second
    /// [`DisplayRevertPending`] safety countdown so unconfirmed display changes auto-revert.
    ///
    /// If a revert countdown is already active, preserves the original confirmed baseline layout
    /// so subsequent unconfirmed edits still revert to the last known-good configuration.
    pub fn apply_display_draft(&mut self) {
        let previous = self.display_revert_pending.as_ref().map_or_else(
            || self.displays.outputs.clone(),
            |pending| pending.previous_outputs.clone(),
        );
        match self.host.save_display_layout(&self.display_draft_outputs) {
            Ok(()) => {
                self.save_error = None;
                self.status_banner = None;
                self.display_revert_pending = Some(DisplayRevertPending {
                    previous_outputs: previous,
                    remaining_secs: DISPLAY_REVERT_TIMEOUT_SECS,
                    last_tick: Instant::now(),
                });
                self.displays = self.host.load_displays();
                self.display_draft_outputs = self.displays.outputs.clone();
            }
            Err(err) => {
                tracing::warn!(error = %err, "kylver-settings display layout apply failed");
                self.save_error = Some(err);
                self.status_banner = None;
            }
        }
    }

    /// Confirms the applied display layout and cancels any active revert countdown.
    pub fn keep_display_changes(&mut self) {
        self.display_revert_pending = None;
        self.save_error = None;
        self.status_banner = Some("Display changes kept".to_owned());
    }

    /// Reverts the active display layout back to the snapshot captured before
    /// [`Self::apply_display_draft`].
    pub fn revert_display_changes(&mut self) {
        let Some(pending) = self.display_revert_pending.take() else {
            return;
        };
        self.record_host_result(
            self.host.save_display_layout(&pending.previous_outputs),
            Some("Reverted display settings to previous configuration".to_owned()),
        );
        self.displays = self.host.load_displays();
        self.display_draft_outputs = self.displays.outputs.clone();
    }

    /// Advances any active [`Self::display_revert_pending`] countdown using `now`, automatically
    /// reverting unconfirmed display changes when remaining seconds reach `0`.
    ///
    /// Advances `last_tick` by whole seconds (`Duration::from_secs(elapsed_secs)`) so sub-second
    /// polling remainders never drift the 15-second countdown.
    ///
    /// Returns `true` when countdown state changed and the UI should redraw.
    pub fn tick_display_revert_countdown(&mut self, now: Instant) -> bool {
        let Some(pending) = self.display_revert_pending.as_mut() else {
            return false;
        };
        let elapsed_secs = now.saturating_duration_since(pending.last_tick).as_secs();
        if elapsed_secs == 0 {
            return false;
        }
        let step = elapsed_secs.min(u64::from(u8::MAX)) as u8;
        pending.last_tick += Duration::from_secs(elapsed_secs);
        pending.remaining_secs = pending.remaining_secs.saturating_sub(step);
        if pending.remaining_secs == 0 {
            self.revert_display_changes();
        }
        true
    }

    fn record_display_update<T>(
        &mut self,
        result: Result<T, String>,
        apply: impl FnOnce(&mut DisplaysSnapshot, T),
    ) {
        match result {
            Ok(updated) => {
                apply(&mut self.displays, updated);
                self.save_error = None;
            }
            Err(err) => {
                self.save_error = Some(err);
                self.status_banner = None;
            }
        }
    }

    /// Sets internal panel sysfs backlight brightness (`1..=100%`).
    pub fn set_display_backlight(&mut self, percent: u32) {
        let result = self
            .host
            .set_backlight_percent(percent.clamp(1, 100))
            .inspect_err(|err| {
                tracing::warn!(error = %err, "kylver-settings backlight update failed");
            });
        self.record_display_update(result, |displays, status| displays.backlight = status);
    }

    /// Sets external monitor DDC/CI brightness (`0..=100%`) for `connector`.
    pub fn set_display_ddc_brightness(&mut self, connector: &str, percent: u32) {
        let result = self.host.set_ddc_brightness(connector, percent.min(100)).inspect_err(|err| {
                tracing::warn!(error = %err, connector, "kylver-settings DDC brightness update failed");
        });
        self.record_display_update(result, |displays, updated| {
            displays
                .ddc_brightness
                .insert(connector.to_owned(), updated);
        });
    }

    /// Applies and persists updated [`NightLightSettings`] via [`Self::host`].
    pub fn set_night_light(&mut self, settings: NightLightSettings) {
        let result = self.host.set_night_light(&settings).inspect_err(|err| {
            tracing::warn!(error = %err, "kylver-settings Night Light update failed");
        });
        self.record_display_update(result, |displays, updated| displays.night_light = updated);
    }
}
