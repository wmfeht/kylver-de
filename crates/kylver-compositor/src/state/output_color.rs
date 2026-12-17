// SPDX-License-Identifier: MIT

//! Per-output hardware CRTC gamma control, Gamma <-> Night Light color policy arbitration, and
//! Night Light ramp/command synchronization on [`KylverState`].

use std::time::{Duration, Instant};

use kylver_core::OutputId;
use kylver_protocol::ipc::{NightLightCommand, NightLightSnapshot};

use crate::gamma_control::{OutputColorPlan, PendingGammaUpdate};

use super::KylverState;

fn should_push_night_light_snapshot(
    was_ramping: bool,
    still_ramping: bool,
    last_push: Option<Instant>,
    now: Instant,
) -> bool {
    const RAMP_SNAPSHOT_INTERVAL: Duration = Duration::from_millis(100);
    if !still_ramping || !was_ramping {
        return true;
    }
    last_push.is_none_or(|prev| now.saturating_duration_since(prev) >= RAMP_SNAPSHOT_INTERVAL)
}

impl KylverState {
    /// Updates the advertised hardware CRTC gamma LUT size for output `id` (`0` marks gamma
    /// control unsupported on that output).
    ///
    /// If an active `zwlr_gamma_control_v1` client is revoked because `gamma_size` is unsupported
    /// or changed from the ramp size previously advertised to that client, clears
    /// `gamma_controlled`, refreshes shell snapshots, and marks a redraw.
    pub fn set_output_gamma_size(&mut self, id: OutputId, gamma_size: u32) {
        if self.gamma_control.set_output_gamma_size(id, gamma_size) {
            if let Some(managed) = self.outputs.get_mut(id) {
                managed.info.gamma_controlled = false;
            }
            self.push_shell_state_snapshot();
            self.needs_redraw = true;
        }
    }

    /// Drains all queued per-output [`PendingGammaUpdate`]s produced by `zwlr_gamma_control_v1`.
    #[must_use]
    pub fn take_pending_gamma_updates(
        &mut self,
    ) -> std::collections::BTreeMap<OutputId, PendingGammaUpdate> {
        self.gamma_control.take_pending_updates()
    }

    /// Drains the queued [`PendingGammaUpdate`] for a single output `id`, if any.
    #[must_use]
    pub fn take_pending_gamma_update_for(&mut self, id: OutputId) -> Option<PendingGammaUpdate> {
        self.gamma_control.take_pending_update_for(id)
    }

    /// Resolves the deterministic Gamma <-> Night Light [`OutputColorPlan`] for output `id` using
    /// live `zwlr_gamma_control_v1` ownership state and [`Self::color_arbiter`].
    #[must_use]
    pub fn resolve_output_color_policy(
        &self,
        id: OutputId,
        night_light_kelvin: u32,
        hw_ctm_supported: bool,
    ) -> OutputColorPlan {
        self.color_arbiter.resolve(
            id,
            self.gamma_control.has_active_lut(id),
            night_light_kelvin,
            hw_ctm_supported,
        )
    }

    /// Resolves the deterministic Gamma <-> Night Light [`OutputColorPlan`] for output `id` using
    /// the current live color temperature from [`Self::night_light`].
    #[must_use]
    pub fn resolve_output_color_policy_for_night_light(
        &self,
        id: OutputId,
        hw_ctm_supported: bool,
    ) -> OutputColorPlan {
        self.resolve_output_color_policy(id, self.night_light.effective_kelvin(), hw_ctm_supported)
    }

    /// Returns the connector names of all outputs currently yielded to an active
    /// `zwlr_gamma_control_v1` client LUT.
    #[must_use]
    pub fn night_light_yielded_outputs(&self) -> Vec<String> {
        self.outputs
            .iter()
            .filter(|managed| self.gamma_control.has_active_lut(managed.id))
            .map(|managed| managed.info.name.clone())
            .collect()
    }

    /// Builds a live [`NightLightSnapshot`] combining [`Self::night_light`] state with currently
    /// yielded `zwlr_gamma_control_v1` outputs.
    #[must_use]
    pub fn night_light_snapshot(&self) -> NightLightSnapshot {
        self.night_light
            .snapshot(self.night_light_yielded_outputs())
    }

    /// Executes a [`NightLightCommand`] (control IPC / `kylverctl`), refreshing shell snapshots
    /// and marking a redraw on any state change.
    ///
    /// # Errors
    /// Returns a human-readable validation error if command arguments are invalid.
    pub fn apply_night_light_command(
        &mut self,
        command: NightLightCommand,
    ) -> Result<NightLightSnapshot, String> {
        let mutated = self.night_light.apply_command(command)?;
        if mutated {
            self.push_shell_state_snapshot();
            self.last_night_light_snapshot_push = Some(Instant::now());
            self.needs_redraw = true;
        }
        Ok(self.night_light_snapshot())
    }

    /// Applies a `kylver_shell_manager_v1.set_night_light` update from `kylver-shell`, pushing an
    /// updated `CompositorSnapshot` and marking a redraw.
    pub fn apply_shell_night_light(&mut self, enabled: bool, temperature_k: u32, mode: &str) {
        self.night_light
            .apply_shell_set(enabled, temperature_k, mode);
        self.push_shell_state_snapshot();
        self.last_night_light_snapshot_push = Some(Instant::now());
        self.needs_redraw = true;
    }

    /// Advances the Night Light toggle ramp and adaptive schedule evaluator, marking a redraw
    /// whenever the effective color temperature or schedule state changes and pushing
    /// `CompositorSnapshot` updates on start, completion, and at most every `100 ms` during an
    /// active `1200 ms` toggle ramp.
    pub fn tick_night_light(&mut self) -> bool {
        let was_ramping = self.night_light.is_toggle_ramping();
        let changed = self.night_light.tick();
        if !changed {
            return false;
        }
        self.needs_redraw = true;
        let now = Instant::now();
        let still_ramping = self.night_light.is_toggle_ramping();
        if should_push_night_light_snapshot(
            was_ramping,
            still_ramping,
            self.last_night_light_snapshot_push,
            now,
        ) {
            self.push_shell_state_snapshot();
            self.last_night_light_snapshot_push = Some(now);
        }
        true
    }
}
