// SPDX-License-Identifier: MIT

//! Surface inhibitor lifetimes and reference counts.
use super::{IdleTracker, KylverState};
use smithay::{
    reexports::wayland_server::{
        DisplayHandle, Resource, backend::ClientId, protocol::wl_surface::WlSurface,
    },
    utils::IsAlive,
    wayland::idle_inhibit::IdleInhibitHandler,
};
use std::time::Instant;

impl IdleTracker {
    /// Returns the number of distinct surfaces currently holding at least one
    /// `zwp_idle_inhibitor_v1`.
    #[must_use]
    pub fn inhibitor_surface_count(&self) -> usize {
        self.inhibiting_surfaces.len()
    }

    /// Returns the total reference-counted number of active `zwp_idle_inhibitor_v1` locks across
    /// all surfaces.
    #[must_use]
    pub fn total_inhibitor_count(&self) -> usize {
        self.inhibiting_surfaces
            .values()
            .map(|(_, count)| *count)
            .sum()
    }

    /// Iterates over all tracked `WlSurface`s currently holding an idle inhibitor.
    pub fn inhibiting_surfaces(&self) -> impl Iterator<Item = &WlSurface> {
        self.inhibiting_surfaces
            .values()
            .map(|(surface, _)| surface)
    }

    /// Returns `true` when `surface` itself holds at least one active `zwp_idle_inhibitor_v1`.
    #[must_use]
    pub fn surface_has_inhibitor(&self, surface: &WlSurface) -> bool {
        self.inhibiting_surfaces
            .get(&surface.id())
            .is_some_and(|(surf, count)| *count > 0 && surf.is_alive() && surf.alive())
    }

    /// Returns `true` when any live surface owned by `client_id` holds an active
    /// `zwp_idle_inhibitor_v1`.
    #[must_use]
    pub fn client_has_inhibitor(&self, display: &DisplayHandle, client_id: &ClientId) -> bool {
        self.inhibiting_surfaces.values().any(|(surf, count)| {
            *count > 0
                && surf.is_alive()
                && surf.alive()
                && display
                    .get_client(surf.id())
                    .is_ok_and(|client| &client.id() == client_id)
        })
    }

    /// Increments the reference-counted idle inhibitor lock on `surface`.
    pub fn add_inhibitor(&mut self, surface: WlSurface) {
        let id = surface.id();
        self.inhibiting_surfaces
            .entry(id)
            .and_modify(|(_, count)| *count = count.saturating_add(1))
            .or_insert((surface, 1));
    }

    /// Decrements the reference-counted idle inhibitor lock on `surface`, removing the entry when
    /// the count reaches zero.
    pub fn remove_inhibitor(&mut self, surface: &WlSurface) {
        let id = surface.id();
        if let Some((_, count)) = self.inhibiting_surfaces.get_mut(&id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.inhibiting_surfaces.remove(&id);
            }
        }
    }

    /// Removes all inhibitor entries associated with a destroyed `wl_surface`, returning `true`
    /// if the surface had any active inhibitors.
    pub fn remove_surface(&mut self, surface: &WlSurface) -> bool {
        self.inhibiting_surfaces.remove(&surface.id()).is_some()
    }

    /// Prunes any inhibiting surfaces whose underlying `wl_surface` is no longer alive.
    pub fn prune_dead_inhibitors(&mut self) -> usize {
        let before = self.inhibiting_surfaces.len();
        self.inhibiting_surfaces
            .retain(|_, (surface, count)| *count > 0 && surface.is_alive() && surface.alive());
        before.saturating_sub(self.inhibiting_surfaces.len())
    }
}

impl IdleInhibitHandler for KylverState {
    fn inhibit(&mut self, surface: WlSurface) {
        self.idle_tracker.add_inhibitor(surface);
        self.recompute_idle_inhibition(Instant::now());
        self.reevaluate_stashed_windows();
    }

    fn uninhibit(&mut self, surface: WlSurface) {
        self.idle_tracker.remove_inhibitor(&surface);
        self.recompute_idle_inhibition(Instant::now());
        self.reevaluate_stashed_windows();
    }
}
