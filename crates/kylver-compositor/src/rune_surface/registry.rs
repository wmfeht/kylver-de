// SPDX-License-Identifier: MIT

//! Surface and panel lookup, lifetime tracking, and deferred notifications.

use super::*;

impl Default for RuneSurfaceState {
    fn default() -> Self {
        Self::new()
    }
}

impl RuneSurfaceState {
    /// Creates an empty `kylver_rune_surface_v1` state tracker.
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_seq: 1,
            managers: Vec::new(),
            surfaces: HashMap::new(),
            panel_to_surface: BTreeMap::new(),
            removed_panel_ids: Vec::new(),
            pending_frame_dones: Vec::new(),
            atlas_resync_needed: false,
        }
    }

    /// Allocates the next monotonic [`PanelId`] in the disjoint `kylver_rune_surface_v1` space
    /// (with [`RUNE_SURFACE_PANEL_ID_BIT`] set).
    pub fn allocate_panel_id(&mut self) -> PanelId {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        PanelId(RUNE_SURFACE_PANEL_ID_BIT | seq)
    }

    /// Returns the number of currently attached `kylver_rune_surface_v1` surfaces.
    #[must_use]
    pub fn len(&self) -> usize {
        self.surfaces.len()
    }

    /// Returns `true` when no `kylver_rune_surface_v1` surfaces are currently attached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.surfaces.is_empty()
    }

    /// Returns `true` if any live attached Rune surface requested another animation frame on its
    /// latest commit.
    #[must_use]
    pub fn any_wants_next_frame(&self) -> bool {
        self.surfaces
            .values()
            .any(|record| record.wants_next_frame && record.surface.is_alive())
    }

    /// Returns `true` if any live attached Rune surface has an unconsumed `commit_frame` waiting
    /// for GPU synchronization.
    #[must_use]
    pub fn has_pending_commits(&self) -> bool {
        self.surfaces
            .values()
            .any(|record| record.pending_commit.is_some() && record.surface.is_alive())
    }

    /// Removes any attached `kylver_rune_surface_v1` records whose target `wl_surface` is no
    /// longer alive and queues their [`PanelId`]s for GPU cleanup.
    pub fn prune_dead_surfaces(&mut self) -> Vec<PanelId> {
        let dead: Vec<(ObjectId, PanelId)> = self
            .surfaces
            .iter()
            .filter(|(_, record)| !record.surface.is_alive())
            .map(|(surface_id, record)| (surface_id.clone(), record.id))
            .collect();
        let mut pruned = Vec::with_capacity(dead.len());
        for (surface_id, panel_id) in dead {
            if self.surfaces.remove(&surface_id).is_some() {
                self.panel_to_surface.remove(&panel_id);
                self.removed_panel_ids.push(panel_id);
                pruned.push(panel_id);
            }
        }
        pruned
    }

    /// Returns `true` if any deferred `frame_done` acknowledgements are awaiting emission.
    #[must_use]
    pub fn has_pending_frame_dones(&self) -> bool {
        !self.pending_frame_dones.is_empty()
    }

    /// Queues a `kylver_rune_surface_v1.frame_done(slot_idx, frame_seq)` acknowledgement to be
    /// emitted once the compositor presents the current frame (VBlank on DRM / submit on nested).
    pub fn queue_frame_done(&mut self, panel_id: PanelId, slot_idx: u32, frame_seq: u32) {
        self.pending_frame_dones
            .push((panel_id, slot_idx, frame_seq));
    }

    /// Emits all deferred `kylver_rune_surface_v1.frame_done` acknowledgements for still-alive
    /// surfaces and clears the queue.
    pub fn flush_frame_dones(&mut self) {
        for (panel_id, slot_idx, frame_seq) in std::mem::take(&mut self.pending_frame_dones) {
            if let Some(record) = self.by_panel_id(panel_id)
                && record.resource.is_alive()
            {
                record.resource.frame_done(slot_idx, frame_seq);
            }
        }
    }

    /// Drains [`PanelId`]s of surfaces that were destroyed or replaced since the previous GPU host
    /// sync.
    pub fn take_removed_panel_ids(&mut self) -> Vec<PanelId> {
        std::mem::take(&mut self.removed_panel_ids)
    }

    pub fn mark_atlas_resync_needed(&mut self) {
        self.atlas_resync_needed = true;
    }

    pub fn flush_pending_atlas_resync(&mut self) -> bool {
        if !self.atlas_resync_needed {
            return false;
        }
        self.send_gpu_reset();
        true
    }

    /// Broadcasts `gpu_reset()` to all live `kylver_rune_surface_manager_v1` globals after host
    /// GPU recovery.
    pub fn send_gpu_reset(&mut self) {
        self.atlas_resync_needed = false;
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        for (_, manager) in &self.managers {
            manager.gpu_reset();
        }
    }

    /// Looks up a Rune surface attachment by its target `wl_surface`'s [`ObjectId`].
    #[must_use]
    pub fn surface(&self, surface_id: &ObjectId) -> Option<&RuneSurfaceRecord> {
        self.surfaces.get(surface_id)
    }

    /// Looks up a mutable Rune surface attachment by its target `wl_surface`'s [`ObjectId`].
    #[must_use]
    pub fn surface_mut(&mut self, surface_id: &ObjectId) -> Option<&mut RuneSurfaceRecord> {
        self.surfaces.get_mut(surface_id)
    }

    /// Looks up a Rune surface attachment by its internal [`PanelId`].
    #[must_use]
    pub fn by_panel_id(&self, panel_id: PanelId) -> Option<&RuneSurfaceRecord> {
        let surface_id = self.panel_to_surface.get(&panel_id)?;
        self.surfaces.get(surface_id)
    }

    /// Looks up a mutable Rune surface attachment by its internal [`PanelId`].
    #[must_use]
    pub fn by_panel_id_mut(&mut self, panel_id: PanelId) -> Option<&mut RuneSurfaceRecord> {
        let surface_id = self.panel_to_surface.get(&panel_id)?.clone();
        self.surfaces.get_mut(&surface_id)
    }

    /// Returns an iterator over all attached Rune surfaces.
    pub fn surfaces(&self) -> impl Iterator<Item = &RuneSurfaceRecord> {
        self.surfaces.values()
    }

    /// Returns a mutable iterator over all attached Rune surfaces.
    pub fn surfaces_mut(&mut self) -> impl Iterator<Item = &mut RuneSurfaceRecord> {
        self.surfaces.values_mut()
    }

    pub(super) fn register_manager(
        &mut self,
        client_id: ClientId,
        manager: KylverRuneSurfaceManagerV1,
    ) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        self.managers.push((client_id, manager));
    }

    pub(super) fn remove_manager(&mut self, manager: &KylverRuneSurfaceManagerV1) {
        self.managers
            .retain(|(_, existing)| existing != manager && existing.is_alive());
    }

    pub(super) fn insert_surface(&mut self, record: RuneSurfaceRecord) {
        let surface_id = record.surface_id.clone();
        let panel_id = record.id;
        if let Some(previous) = self.surfaces.insert(surface_id.clone(), record) {
            self.panel_to_surface.remove(&previous.id);
            self.removed_panel_ids.push(previous.id);
        }
        self.panel_to_surface.insert(panel_id, surface_id);
    }

    pub(super) fn remove_surface(
        &mut self,
        surface_id: &ObjectId,
        panel_id: PanelId,
    ) -> Option<RuneSurfaceRecord> {
        let matches = self
            .surfaces
            .get(surface_id)
            .is_some_and(|record| record.id == panel_id);
        if !matches {
            return None;
        }
        let removed = self.surfaces.remove(surface_id)?;
        self.panel_to_surface.remove(&panel_id);
        self.removed_panel_ids.push(panel_id);
        Some(removed)
    }
}
