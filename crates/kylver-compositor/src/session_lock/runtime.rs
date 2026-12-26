// SPDX-License-Identifier: MIT

use super::*;

#[derive(Debug, Clone)]
pub struct LockSurfaceEntry {
    pub lock_surface: LockSurface,
    pub output_id: OutputId,
    pub output_name: String,
    pub configured_size: (u32, u32),
    pub committed_frame: bool,
}

#[derive(Debug)]
pub struct ActiveLockSession {
    pub lock_resource: ExtSessionLockV1,
    pub client_id: ClientId,
    pub confirmed: bool,
    pub pending_locked_outputs: HashSet<OutputId>,
    pub surfaces: HashMap<OutputId, LockSurfaceEntry>,
}

#[derive(Debug, Default)]
pub struct SessionLockRuntime {
    pub active: Option<ActiveLockSession>,
    pub policy: LockPolicy,
    pub pending_media_keys: Vec<LockedMediaKey>,
    pub(super) powered_off_outputs: HashSet<OutputId>,
    pub(super) presentation_paused: bool,
}

impl SessionLockRuntime {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn has_live_lock(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|session| session.lock_resource.is_alive())
    }

    #[must_use]
    pub fn has_confirmed_lock(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(ActiveLockSession::is_confirmed_live)
    }

    #[must_use]
    pub fn has_pending_locked_outputs(&self) -> bool {
        self.active.as_ref().is_some_and(|session| {
            !session.confirmed
                && session.lock_resource.is_alive()
                && !session.pending_locked_outputs.is_empty()
        })
    }

    #[must_use]
    pub fn is_output_pending_locked(&self, output_id: OutputId) -> bool {
        self.active.as_ref().is_some_and(|session| {
            !session.confirmed
                && session.lock_resource.is_alive()
                && session.pending_locked_outputs.contains(&output_id)
        })
    }

    #[must_use]
    pub fn is_output_powered_off(&self, output_id: OutputId) -> bool {
        self.powered_off_outputs.contains(&output_id)
    }

    #[must_use]
    pub const fn is_presentation_paused(&self) -> bool {
        self.presentation_paused
    }

    pub fn handle_output_removed(&mut self, output_id: OutputId) {
        self.powered_off_outputs.remove(&output_id);
    }

    #[must_use]
    pub fn active_lock_matches(&self, lock: &ExtSessionLockV1) -> bool {
        self.active.as_ref().is_some_and(|session| {
            session.lock_resource.is_alive() && session.lock_resource.id() == lock.id()
        })
    }

    #[must_use]
    pub fn active_confirmed_lock_matches(&self, lock: &ExtSessionLockV1) -> bool {
        self.active.as_ref().is_some_and(|session| {
            session.confirmed
                && session.lock_resource.is_alive()
                && session.lock_resource.id() == lock.id()
        })
    }

    #[must_use]
    pub fn active_client_id(&self) -> Option<ClientId> {
        self.active
            .as_ref()
            .filter(|session| session.lock_resource.is_alive())
            .map(|session| session.client_id.clone())
    }

    #[must_use]
    pub fn is_secure(&self, independent_outputs: &[OutputId]) -> bool {
        let Some(session) = self.active.as_ref() else {
            return false;
        };
        if !session.is_confirmed_live() || independent_outputs.is_empty() {
            return false;
        }
        independent_outputs.iter().all(|output_id| {
            session
                .surfaces
                .get(output_id)
                .is_some_and(|entry| entry.committed_frame && entry.lock_surface.alive())
        })
    }

    #[must_use]
    pub fn surface_for_output(&self, output_id: OutputId) -> Option<&LockSurfaceEntry> {
        if !self.active.as_ref()?.confirmed {
            return None;
        }
        self.active_surface_for_output(output_id)
    }

    #[must_use]
    pub fn active_surface_for_output(&self, output_id: OutputId) -> Option<&LockSurfaceEntry> {
        let session = self.active.as_ref()?;
        if !session.lock_resource.is_alive() {
            return None;
        }
        session
            .surfaces
            .get(&output_id)
            .filter(|entry| entry.lock_surface.alive())
    }

    #[must_use]
    pub fn committed_surface_for_output(&self, output_id: OutputId) -> Option<&LockSurfaceEntry> {
        self.surface_for_output(output_id)
            .filter(|entry| entry.committed_frame)
    }

    #[must_use]
    pub fn preferred_live_surface(&self) -> Option<&LockSurfaceEntry> {
        let session = self.active.as_ref()?;
        if !session.is_confirmed_live() {
            return None;
        }
        let committed = session
            .surfaces
            .values()
            .filter(|entry| entry.committed_frame && entry.lock_surface.alive())
            .min_by_key(|entry| entry.output_id);
        committed.or_else(|| {
            session
                .surfaces
                .values()
                .filter(|entry| entry.lock_surface.alive())
                .min_by_key(|entry| entry.output_id)
        })
    }

    #[must_use]
    pub fn contains_surface(&self, surface_id: &ObjectId) -> bool {
        self.entry_by_surface(surface_id).is_some()
    }

    pub(super) fn entry_by_surface(&self, surface_id: &ObjectId) -> Option<&LockSurfaceEntry> {
        self.active
            .as_ref()?
            .surfaces
            .values()
            .find(|entry| entry.matches(surface_id))
    }

    #[must_use]
    pub fn find_entry_by_surface_mut(
        &mut self,
        surface_id: &ObjectId,
    ) -> Option<&mut LockSurfaceEntry> {
        self.active
            .as_mut()?
            .surfaces
            .values_mut()
            .find(|entry| entry.matches(surface_id))
    }

    pub fn live_surfaces(&self) -> impl Iterator<Item = &LockSurfaceEntry> {
        self.active
            .iter()
            .filter(|session| session.confirmed && session.lock_resource.is_alive())
            .flat_map(|session| session.surfaces.values())
            .filter(|entry| entry.lock_surface.alive())
    }

    pub fn prune_dead_surfaces(&mut self) -> bool {
        self.retain_surfaces(|entry| entry.lock_surface.alive())
    }

    pub fn remove_surface_by_resource(&mut self, lock_surface_id: &ObjectId) -> bool {
        self.retain_surfaces(|entry| entry.lock_surface.shell_surface().id() != *lock_surface_id)
    }

    fn retain_surfaces(&mut self, keep: impl Fn(&LockSurfaceEntry) -> bool) -> bool {
        let Some(session) = self.active.as_mut() else {
            return false;
        };
        let before = session.surfaces.len();
        session.surfaces.retain(|_, entry| keep(entry));
        session.surfaces.len() != before
    }

    pub fn clear(&mut self) {
        self.active = None;
    }

    pub fn record_media_key(&mut self, key: LockedMediaKey) {
        self.pending_media_keys.push(key);
    }

    pub fn take_pending_media_keys(&mut self) -> Vec<LockedMediaKey> {
        std::mem::take(&mut self.pending_media_keys)
    }
}

impl ActiveLockSession {
    pub(super) fn is_confirmed_live(&self) -> bool {
        self.confirmed && self.lock_resource.is_alive()
    }
}

impl LockSurfaceEntry {
    fn matches(&self, surface_id: &ObjectId) -> bool {
        self.lock_surface.wl_surface().id() == *surface_id
    }
}
