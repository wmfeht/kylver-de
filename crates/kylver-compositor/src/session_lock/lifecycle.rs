// SPDX-License-Identifier: MIT

use super::*;

impl KylverState {
    pub(super) fn handle_active_lock_crash(&mut self) {
        warn!(
            phase = self.core.session_lock_phase().as_str(),
            "owning ext-session-lock-v1 client died without unlock_and_destroy; entering LockedCrashed"
        );
        self.session_lock.clear();
        if self.core.session_lock_phase() == SessionLockPhase::Locked
            || self.core.session_lock_phase() == SessionLockPhase::Locking
        {
            self.dispatch(Action::SessionLockCrashed);
        }
        self.clear_seat_focus_for_lock();
        self.sync_lock_state_broadcast();
        self.recompute_idle_inhibition(std::time::Instant::now());
        self.needs_redraw = true;
    }

    pub fn admin_unlock_from_logind(&mut self) -> bool {
        if !self.core.is_locked() && self.session_lock.active.is_none() {
            return false;
        }

        let client_id = self.session_lock.active_client_id();
        if let Some(active) = self.session_lock.active.take() {
            if let Some(user_data) = active.lock_resource.data::<SessionLockUserData>() {
                user_data.active.store(false, Ordering::Release);
                user_data.locked.store(false, Ordering::Release);
            }
            if active.lock_resource.is_alive() {
                active.lock_resource.finished();
            }
        }

        self.restore_unlocked_desktop();

        info!(
            ?client_id,
            phase = self.core.session_lock_phase().as_str(),
            "administratively unlocked session via trusted systemd-logind"
        );
        true
    }

    pub(super) fn restore_unlocked_desktop(&mut self) {
        self.dispatch(Action::SessionUnlocked);
        self.sync_shell_keyboard_focus();
        self.refresh_pointer_focus(self.elapsed_ms());
        let _ = self.poll_clipboard_persistence();
        self.needs_redraw = true;
    }

    pub(super) fn refresh_lock_surfaces(&mut self) {
        self.sync_lock_keyboard_focus();
        self.refresh_pointer_focus(self.elapsed_ms());
        self.sync_lock_state_broadcast();
        self.recompute_idle_inhibition(std::time::Instant::now());
        self.needs_redraw = true;
    }

    pub(super) fn remove_lock_surface_resource(&mut self, lock_surface_id: &ObjectId) {
        if self
            .session_lock
            .remove_surface_by_resource(lock_surface_id)
            && self.core.is_locked()
        {
            self.refresh_lock_surfaces();
        }
    }

    pub fn poll_session_lock(&mut self) -> bool {
        let mut changed = self.sync_rune_lock_surface_commits();

        let lock_died = self
            .session_lock
            .active
            .as_ref()
            .is_some_and(|active| !active.lock_resource.is_alive());

        if lock_died {
            self.handle_active_lock_crash();
            return true;
        }

        if self.session_lock.prune_dead_surfaces() {
            changed = true;
            if self.core.is_locked() {
                self.refresh_lock_surfaces();
            }
        }

        changed
    }
}
