// SPDX-License-Identifier: MIT

use super::*;

impl KylverState {
    /// Collects all currently active (enabled, powered-on) outputs that must present a blank or
    /// lock-surface frame before `ext_session_lock_v1::locked` may be sent.
    ///
    /// Returns an empty set when display presentation is paused (inactive VT) or no outputs are
    /// enabled and powered on.
    pub(super) fn collect_pending_locked_outputs(&self) -> HashSet<OutputId> {
        if self.session_lock.presentation_paused {
            return HashSet::new();
        }
        self.outputs
            .iter()
            .filter(|out| out.enabled && !self.session_lock.powered_off_outputs.contains(&out.id))
            .map(|out| out.id)
            .collect()
    }

    /// Emits `ext_session_lock_v1::locked` and transitions core state to
    /// [`SessionLockPhase::Locked`] when an accepted lock session has no remaining
    /// `pending_locked_outputs` waiting for initial locked-frame presentation.
    ///
    /// Returns `true` iff `ext_session_lock_v1::locked` was just emitted.
    pub(super) fn try_confirm_pending_session_lock(&mut self) -> bool {
        let (lock_resource, client_id) = {
            let Some(active) = self.session_lock.active.as_mut() else {
                return false;
            };
            if active.confirmed {
                return false;
            }
            if !active.lock_resource.is_alive() {
                self.handle_active_lock_crash();
                return false;
            }
            if !active.pending_locked_outputs.is_empty() {
                return false;
            }
            active.confirmed = true;
            (active.lock_resource.clone(), active.client_id.clone())
        };

        if let Some(user_data) = lock_resource.data::<SessionLockUserData>() {
            user_data.locked.store(true, Ordering::Release);
        }
        lock_resource.locked();
        self.dispatch(Action::SessionLockConfirmed);
        self.refresh_lock_surfaces();
        let _ = self.display_handle.flush_clients();

        info!(
            ?client_id,
            phase = self.core.session_lock_phase().as_str(),
            "confirmed ext-session-lock-v1 session lock after locked frame presentation"
        );
        true
    }

    /// Notifies the session-lock runtime that a locked (blank or lock-surface) frame has been
    /// physically presented on `output_id` (e.g. DRM `DrmEvent::VBlank` completion, post-present
    /// in nested `wgpu::Surface`, or headless present tick).
    ///
    /// Once every required active output has presented a locked frame, emits
    /// `ext_session_lock_v1::locked`, flushes Wayland clients immediately, and returns `true`.
    pub fn mark_output_locked_frame_presented(&mut self, output_id: OutputId) -> bool {
        let should_try_confirm = {
            let Some(active) = self.session_lock.active.as_mut() else {
                return false;
            };
            if active.confirmed {
                return false;
            }
            if !active.lock_resource.is_alive() {
                self.handle_active_lock_crash();
                return false;
            }
            let _ = active.pending_locked_outputs.remove(&output_id);
            active.pending_locked_outputs.is_empty()
        };
        if should_try_confirm {
            self.try_confirm_pending_session_lock()
        } else {
            false
        }
    }

    /// Marks every currently enabled output as having presented a locked frame.
    ///
    /// Used by the headless backend frame tick and deterministic direct-state tests. Returns
    /// `true` iff `ext_session_lock_v1::locked` was just emitted.
    pub fn mark_all_outputs_locked_frame_presented(&mut self) -> bool {
        let ids: Vec<OutputId> = self
            .outputs
            .iter()
            .filter(|out| out.enabled)
            .map(|out| out.id)
            .collect();
        let mut confirmed = false;
        for id in ids {
            if self.mark_output_locked_frame_presented(id) {
                confirmed = true;
            }
        }
        if !confirmed {
            confirmed = self.try_confirm_pending_session_lock();
        }
        confirmed
    }
}
