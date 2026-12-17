// SPDX-License-Identifier: MIT

use super::*;

/// Per-output `ext_session_lock_surface_v1` tracking record owned by an [`ActiveLockSession`].
#[derive(Debug, Clone)]
pub struct LockSurfaceEntry {
    /// Handle wrapping the `ext_session_lock_surface_v1` resource and its `wl_surface`.
    pub lock_surface: LockSurface,
    /// Stable compositor output identifier owning this lock surface.
    pub output_id: OutputId,
    /// Connector name of the output (e.g. `"DP-1"`, `"eDP-1"`, `"kylver-0"`).
    pub output_name: String,
    /// Logical `(width, height)` configured on this lock surface.
    pub configured_size: (u32, u32),
    /// Whether the owning locker has committed at least one valid frame (`wl_buffer` or a
    /// `kylver_rune_surface_v1` frame matching [`Self::configured_size`]).
    pub committed_frame: bool,
}

/// Live `ext-session-lock-v1` session held by a single Wayland client.
#[derive(Debug)]
pub struct ActiveLockSession {
    /// Active `ext_session_lock_v1` protocol resource for the owning locker client.
    pub lock_resource: ExtSessionLockV1,
    /// Wayland client identifier of the owning locker.
    pub client_id: ClientId,
    /// Whether `ext_session_lock_v1::locked` has been sent to the owning client.
    pub confirmed: bool,
    /// Active (enabled and powered-on) outputs that still must present a blank or lock-surface
    /// frame before `ext_session_lock_v1::locked` may be emitted.
    ///
    /// Empty once [`Self::confirmed`] is `true`.
    pub pending_locked_outputs: HashSet<OutputId>,
    /// Per-output lock surfaces keyed by compositor [`OutputId`].
    pub surfaces: HashMap<OutputId, LockSurfaceEntry>,
}

/// Compositor-side runtime state for `ext-session-lock-v1` sessions, per-output lock surfaces,
/// commit-readiness evaluation, and locked key policies.
#[derive(Debug, Default)]
pub struct SessionLockRuntime {
    /// Active lock session (either awaiting initial locked-frame presentation or confirmed), if
    /// any (`None` when unlocked, waiting for a locker to connect, or crashed).
    pub active: Option<ActiveLockSession>,
    /// Policy governing VT switching and media/brightness keys while locked.
    pub policy: LockPolicy,
    /// Queue of opted-in [`LockedMediaKey`] presses intercepted while locked for downstream
    /// audio/backlight dispatch hooks.
    pub pending_media_keys: Vec<LockedMediaKey>,
    /// Outputs currently powered off / blanked by the active backend (e.g. DRM CRTC cleared via
    /// DPMS-off or nested solid-black standby already presented).
    pub(super) powered_off_outputs: HashSet<OutputId>,
    /// Whether display presentation is currently paused at the session level (e.g. DRM VT
    /// switched away via `SessionEvent::PauseSession`).
    pub(super) presentation_paused: bool,
}

impl SessionLockRuntime {
    /// Creates an unlocked [`SessionLockRuntime`] with default [`LockPolicy`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` if a live lock session is active (either awaiting initial locked-frame
    /// presentation or already confirmed) and its owning `ext_session_lock_v1` resource is still
    /// alive.
    #[must_use]
    pub fn has_live_lock(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|session| session.lock_resource.is_alive())
    }

    /// Returns `true` if a confirmed lock session (`ext_session_lock_v1::locked` already sent) is
    /// active and its owning resource is still alive.
    #[must_use]
    pub fn has_confirmed_lock(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(ActiveLockSession::is_confirmed_live)
    }

    /// Returns `true` if an accepted lock session is currently waiting for one or more active
    /// outputs to present a blank or lock-surface frame before emitting
    /// `ext_session_lock_v1::locked`.
    #[must_use]
    pub fn has_pending_locked_outputs(&self) -> bool {
        self.active.as_ref().is_some_and(|session| {
            !session.confirmed
                && session.lock_resource.is_alive()
                && !session.pending_locked_outputs.is_empty()
        })
    }

    /// Returns `true` if `output_id` is currently awaited before `ext_session_lock_v1::locked` can
    /// be emitted.
    #[must_use]
    pub fn is_output_pending_locked(&self, output_id: OutputId) -> bool {
        self.active.as_ref().is_some_and(|session| {
            !session.confirmed
                && session.lock_resource.is_alive()
                && session.pending_locked_outputs.contains(&output_id)
        })
    }

    /// Returns `true` if `output_id` is currently tracked as powered off (DPMS-off / blanked) for
    /// session-lock presentation gating.
    #[must_use]
    pub fn is_output_powered_off(&self, output_id: OutputId) -> bool {
        self.powered_off_outputs.contains(&output_id)
    }

    /// Returns `true` if display presentation is currently paused (e.g. inactive VT session).
    #[must_use]
    pub const fn is_presentation_paused(&self) -> bool {
        self.presentation_paused
    }

    /// Removes `output_id` from tracked powered-off outputs when an output is unplugged.
    pub fn handle_output_removed(&mut self, output_id: OutputId) {
        self.powered_off_outputs.remove(&output_id);
    }

    /// Returns `true` iff `lock` is the exact live `ext_session_lock_v1` resource owning the
    /// active lock session (whether awaiting initial frame presentation or already confirmed).
    #[must_use]
    pub fn active_lock_matches(&self, lock: &ExtSessionLockV1) -> bool {
        self.active.as_ref().is_some_and(|session| {
            session.lock_resource.is_alive() && session.lock_resource.id() == lock.id()
        })
    }

    /// Returns `true` iff `lock` is the exact live, confirmed (`locked()` already sent)
    /// `ext_session_lock_v1` resource owning the active lock session.
    #[must_use]
    pub fn active_confirmed_lock_matches(&self, lock: &ExtSessionLockV1) -> bool {
        self.active.as_ref().is_some_and(|session| {
            session.confirmed
                && session.lock_resource.is_alive()
                && session.lock_resource.id() == lock.id()
        })
    }

    /// Returns the Wayland [`ClientId`] of the currently live owning locker (whether awaiting
    /// initial frame presentation or already confirmed), if any.
    #[must_use]
    pub fn active_client_id(&self) -> Option<ClientId> {
        self.active
            .as_ref()
            .filter(|session| session.lock_resource.is_alive())
            .map(|session| session.client_id.clone())
    }

    /// Returns `true` iff the active lock is confirmed, its client is alive,
    /// `independent_outputs` is non-empty, and every output in `independent_outputs` has a live
    /// lock surface with `committed_frame == true`.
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

    /// Looks up the lock surface entry registered for `output_id` on the confirmed active lock
    /// session, if any.
    #[must_use]
    pub fn surface_for_output(&self, output_id: OutputId) -> Option<&LockSurfaceEntry> {
        if !self.active.as_ref()?.confirmed {
            return None;
        }
        self.active_surface_for_output(output_id)
    }

    /// Looks up the lock surface entry registered for `output_id` on the active lock session
    /// (including while initial locked-frame presentation is still pending), if any.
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

    /// Looks up the committed, live lock surface entry for `output_id`.
    ///
    /// Returns `None` if no confirmed live lock exists, if `output_id` has no lock surface, or if
    /// that lock surface has not yet committed a valid frame.
    #[must_use]
    pub fn committed_surface_for_output(&self, output_id: OutputId) -> Option<&LockSurfaceEntry> {
        self.surface_for_output(output_id)
            .filter(|entry| entry.committed_frame)
    }

    /// Returns the deterministic primary live lock surface (lowest [`OutputId`], preferring a
    /// surface with `committed_frame == true` when available).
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

    /// Returns `true` if `surface_id` matches a tracked lock surface in the active lock session.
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

    /// Finds a mutable lock surface entry matching `surface_id`.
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

    /// Iterates over all live lock surfaces in the active confirmed lock session.
    pub fn live_surfaces(&self) -> impl Iterator<Item = &LockSurfaceEntry> {
        self.active
            .iter()
            .filter(|session| session.confirmed && session.lock_resource.is_alive())
            .flat_map(|session| session.surfaces.values())
            .filter(|entry| entry.lock_surface.alive())
    }

    /// Prunes any lock surface entries whose underlying `wl_surface` or role resource is no longer
    /// alive.
    ///
    /// Returns `true` if any dead entries were removed.
    pub fn prune_dead_surfaces(&mut self) -> bool {
        self.retain_surfaces(|entry| entry.lock_surface.alive())
    }

    /// Removes the lock surface entry matching the given `ext_session_lock_surface_v1` resource ID.
    ///
    /// Returns `true` if an entry was removed.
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

    /// Clears the active lock session and all per-output lock surface entries.
    pub fn clear(&mut self) {
        self.active = None;
    }

    /// Records an opted-in hardware media/brightness key intercepted while locked.
    pub fn record_media_key(&mut self, key: LockedMediaKey) {
        self.pending_media_keys.push(key);
    }

    /// Drains all intercepted hardware media/brightness keys queued while locked.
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
