// SPDX-License-Identifier: MIT

use super::*;

impl KylverState {
    /// Transitions the compositor into [`SessionLockPhase::LockedCrashed`] when the owning
    /// `ext_session_lock_v1` client dies without issuing `unlock_and_destroy`.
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

    /// Administratively unlocks the session in response to a trusted `systemd-logind`
    /// `org.freedesktop.login1.Session.Unlock` signal (`loginctl unlock-session`).
    ///
    /// Terminates any active `ext_session_lock_v1` resource cleanly by marking its lock flag
    /// inactive and emitting `ext_session_lock_v1.finished`, clears `ActiveLockSession`,
    /// dispatches [`Action::SessionUnlocked`], restores keyboard/pointer focus, and marks
    /// `needs_redraw = true`.
    ///
    /// Returns `true` if a locked session (or stale lock handle) was unlocked, or `false` if the
    /// session was already unlocked.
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

    /// Removes a destroyed `ext_session_lock_surface_v1` resource from the active lock session and
    /// immediately resyncs lock focus and redraw so the output falls back to solid black.
    pub(super) fn remove_lock_surface_resource(&mut self, lock_surface_id: &ObjectId) {
        if self
            .session_lock
            .remove_surface_by_resource(lock_surface_id)
            && self.core.is_locked()
        {
            self.refresh_lock_surfaces();
        }
    }

    /// Dead-man crash detector for `ext-session-lock-v1`.
    ///
    /// If the compositor is in [`SessionLockPhase::Locked`] and the owning `ext_session_lock_v1`
    /// resource is no longer alive (locker crashed or disconnected without `unlock_and_destroy`),
    /// clears the dead session, dispatches [`Action::SessionLockCrashed`] (**never**
    /// [`Action::SessionUnlocked`]), strips all keyboard/pointer/selection focus, and marks
    /// `needs_redraw = true` so every output immediately renders solid black.
    ///
    /// Returns `true` if session lock state changed.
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
