// SPDX-License-Identifier: MIT

use super::*;

impl KylverState {
    /// Returns `true` when the active session lock is confirmed, the owning locker is alive, at
    /// least one independent output is enabled, and every independent enabled output has a live
    /// committed lock surface (`wl_buffer` or matching `kylver_rune_surface_v1` frame).
    #[must_use]
    pub fn is_session_lock_secure(&self) -> bool {
        if self.core.session_lock_phase() != SessionLockPhase::Locked {
            return false;
        }
        let Some(active) = self.session_lock.active.as_ref() else {
            return false;
        };
        if !active.is_confirmed_live() {
            return false;
        }
        let independent: Vec<OutputId> = self
            .outputs
            .iter()
            .filter(|out| out.is_independent())
            .map(|out| out.id)
            .collect();
        if independent.is_empty() {
            return false;
        }
        independent.iter().all(|output_id| {
            let Some(entry) = active.surfaces.get(output_id) else {
                return false;
            };
            if !entry.lock_surface.alive() {
                return false;
            }
            entry.committed_frame || self.rune_lock_surface_matches_configured(entry)
        })
    }

    /// Checks whether a live `kylver_rune_surface_v1` lock surface has committed a valid frame
    /// matching `entry.configured_size`.
    fn rune_lock_surface_matches_configured(&self, entry: &LockSurfaceEntry) -> bool {
        let surf_id = entry.lock_surface.wl_surface().id();
        self.rune_surfaces.surface(&surf_id).is_some_and(|record| {
            record.surface.is_alive()
                && record.ring_layout.is_some()
                && (record.last_frame_seq.is_some() || record.pending_commit.is_some())
                && (record.logical_width, record.logical_height) == entry.configured_size
        })
    }

    /// Synchronizes `committed_frame = true` for any active lock surface backed by
    /// `kylver_rune_surface_v1` whose latest valid `commit_frame` matches its configured logical
    /// size.
    ///
    /// Returns `true` if any lock surface newly transitioned to `committed_frame == true`.
    pub fn sync_rune_lock_surface_commits(&mut self) -> bool {
        let Some(active) = self
            .session_lock
            .active
            .as_ref()
            .filter(|lock| lock.lock_resource.is_alive())
        else {
            return false;
        };
        let newly_committed: Vec<_> = active
            .surfaces
            .iter()
            .filter(|(_, entry)| !entry.committed_frame && entry.lock_surface.alive())
            .filter(|(_, entry)| self.rune_lock_surface_matches_configured(entry))
            .map(|(&id, _)| id)
            .collect();
        if newly_committed.is_empty() {
            return false;
        }
        if let Some(active) = self.session_lock.active.as_mut() {
            active.mark_committed(&newly_committed);
        }
        self.refresh_lock_surfaces();
        true
    }

    /// Handles a `wl_surface.commit` for a tracked `ext_session_lock_surface_v1`, marking
    /// `committed_frame = true` when either a valid `wl_buffer` is attached or a matching
    /// `kylver_rune_surface_v1` frame has been committed.
    pub(crate) fn on_lock_surface_commit(
        &mut self,
        surface: &WlSurface,
        has_valid_wl_buffer: bool,
    ) {
        let surf_id = surface.id();
        let rune_ready = self
            .session_lock
            .entry_by_surface(&surf_id)
            .is_some_and(|entry| self.rune_lock_surface_matches_configured(entry));

        if !has_valid_wl_buffer && !rune_ready {
            return;
        }

        let mut became_committed = false;
        if let Some(entry) = self.session_lock.find_entry_by_surface_mut(&surf_id)
            && !entry.committed_frame
        {
            entry.committed_frame = true;
            became_committed = true;
            debug!(
                output = %entry.output_name,
                output_id = entry.output_id.0,
                has_valid_wl_buffer,
                rune_ready,
                "ext_session_lock_surface_v1 committed initial frame"
            );
        }
        if became_committed {
            self.refresh_lock_surfaces();
        } else {
            self.needs_redraw = true;
        }
    }
}

impl ActiveLockSession {
    fn mark_committed(&mut self, newly_committed: &[OutputId]) {
        for output_id in newly_committed {
            if let Some(entry) = self.surfaces.get_mut(output_id) {
                entry.committed_frame = true;
            }
        }
    }
}
