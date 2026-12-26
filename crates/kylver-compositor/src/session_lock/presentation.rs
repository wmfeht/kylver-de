// SPDX-License-Identifier: MIT

use super::*;

impl KylverState {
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
