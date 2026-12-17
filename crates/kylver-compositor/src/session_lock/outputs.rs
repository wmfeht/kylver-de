// SPDX-License-Identifier: MIT

use super::*;
use crate::output_registry::{ManagedOutput, OutputRegistry};

pub(super) fn configure_size(managed: &ManagedOutput) -> (u32, u32) {
    let logical = managed.logical_size();
    let width = u32::try_from(logical.width.max(1)).unwrap_or(1);
    let height = u32::try_from(logical.height.max(1)).unwrap_or(1);
    (width, height)
}

impl SessionLockRuntime {
    fn unconfirmed_session(&mut self) -> Option<&mut ActiveLockSession> {
        self.active.as_mut().filter(|active| !active.confirmed)
    }
}

impl KylverState {
    /// Updates whether `output_id` is currently powered on (`true`) or powered off / blanked
    /// (`false`, e.g. DRM CRTC cleared via DPMS-off or nested DPMS solid-black standby presented)
    /// for `ext-session-lock-v1` presentation gating.
    ///
    /// Powering off an output removes it from any pending lock-confirmation set and immediately
    /// emits `ext_session_lock_v1::locked` if all remaining active outputs have presented.
    /// Returns `true` iff `ext_session_lock_v1::locked` was just emitted.
    pub fn set_output_powered_for_lock(&mut self, output_id: OutputId, powered: bool) -> bool {
        if powered {
            self.session_lock.powered_off_outputs.remove(&output_id);
            if !self.session_lock.presentation_paused {
                self.await_enabled_output(output_id);
            }
            return false;
        }

        self.session_lock.powered_off_outputs.insert(output_id);
        let Some(active) = self.session_lock.unconfirmed_session() else {
            return false;
        };
        active.pending_locked_outputs.remove(&output_id);
        active.pending_locked_outputs.is_empty() && self.try_confirm_pending_session_lock()
    }

    /// Updates whether display presentation is currently paused at the session level (e.g.
    /// inactive VT after `SessionEvent::PauseSession`).
    ///
    /// Pausing presentation clears any pending lock-confirmation outputs and immediately emits
    /// `ext_session_lock_v1::locked` so a lock requested while the VT is inactive never hangs.
    /// Returns `true` iff `ext_session_lock_v1::locked` was just emitted.
    pub fn set_session_lock_presentation_paused(&mut self, paused: bool) -> bool {
        self.session_lock.presentation_paused = paused;
        if !paused {
            return false;
        }
        let Some(active) = self.session_lock.unconfirmed_session() else {
            return false;
        };
        active.pending_locked_outputs.clear();
        self.try_confirm_pending_session_lock()
    }

    /// Adds a newly enabled, powered-on output to `pending_locked_outputs` if an accepted lock is
    /// still waiting for initial locked-frame presentation.
    pub(crate) fn on_output_added_for_session_lock(&mut self, output_id: OutputId) {
        if self.session_lock.presentation_paused
            || self.session_lock.powered_off_outputs.contains(&output_id)
        {
            return;
        }
        self.await_enabled_output(output_id);
    }

    fn await_enabled_output(&mut self, output_id: OutputId) {
        if !self.outputs.get(output_id).is_some_and(|out| out.enabled) {
            return;
        }
        if let Some(active) = self
            .session_lock
            .unconfirmed_session()
            .filter(|active| active.lock_resource.is_alive())
        {
            active.pending_locked_outputs.insert(output_id);
            self.needs_redraw = true;
        }
    }

    /// Re-configures any live lock surfaces whose owning output changed logical dimensions, prunes
    /// entries and pending-locked outputs for removed/disabled outputs, and confirms a pending
    /// lock immediately if no active outputs remain unpresented.
    pub(crate) fn reconfigure_lock_surfaces_for_outputs(&mut self) {
        self.session_lock
            .powered_off_outputs
            .retain(|&output_id| self.outputs.get(output_id).is_some());

        let mut updates = Vec::new();
        let mut removed_any = false;
        let mut should_try_confirm = false;
        if let Some(active) = self.session_lock.active.as_mut() {
            removed_any = active.reconfigure_surfaces(&self.outputs, &mut updates);
            should_try_confirm =
                active.prune_pending_outputs(&self.outputs, &self.session_lock.powered_off_outputs);
        }
        for (output_id, rect, surf) in updates {
            self.sync_surface_outputs_for_lock(&surf, rect, output_id);
        }
        if should_try_confirm {
            let _ = self.try_confirm_pending_session_lock();
        }
        if removed_any && self.core.is_locked() {
            self.sync_lock_keyboard_focus();
            self.refresh_pointer_focus(self.elapsed_ms());
            self.needs_redraw = true;
        }
        self.sync_lock_state_broadcast();
        self.recompute_idle_inhibition(std::time::Instant::now());
    }
}

impl ActiveLockSession {
    fn prune_pending_outputs(
        &mut self,
        outputs: &OutputRegistry,
        powered_off: &HashSet<OutputId>,
    ) -> bool {
        if self.confirmed {
            return false;
        }
        self.pending_locked_outputs.retain(|&id| {
            outputs.get(id).is_some_and(|out| out.enabled) && !powered_off.contains(&id)
        });
        self.pending_locked_outputs.is_empty()
    }

    fn reconfigure_surfaces(
        &mut self,
        outputs: &OutputRegistry,
        updates: &mut Vec<(OutputId, kylver_core::Rect, WlSurface)>,
    ) -> bool {
        let before = self.surfaces.len();
        self.surfaces.retain(|&output_id, entry| {
            if !entry.lock_surface.alive() {
                return false;
            }
            let Some(managed) = outputs.get(output_id).filter(|out| out.is_independent()) else {
                return false;
            };
            let (w, h) = configure_size(managed);
            if entry.configured_size != (w, h) {
                entry.configured_size = (w, h);
                entry.lock_surface.send_configure_size(w, h);
                updates.push((
                    output_id,
                    managed.logical_rect,
                    entry.lock_surface.wl_surface().clone(),
                ));
            }
            true
        });
        self.surfaces.len() != before
    }
}
