// SPDX-License-Identifier: MIT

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
    #[must_use]
    pub fn inhibitor_surface_count(&self) -> usize {
        self.inhibiting_surfaces.len()
    }

    #[must_use]
    pub fn total_inhibitor_count(&self) -> usize {
        self.inhibiting_surfaces
            .values()
            .map(|(_, count)| *count)
            .sum()
    }

    pub fn inhibiting_surfaces(&self) -> impl Iterator<Item = &WlSurface> {
        self.inhibiting_surfaces
            .values()
            .map(|(surface, _)| surface)
    }

    #[must_use]
    pub fn surface_has_inhibitor(&self, surface: &WlSurface) -> bool {
        self.inhibiting_surfaces
            .get(&surface.id())
            .is_some_and(|(surf, count)| *count > 0 && surf.is_alive() && surf.alive())
    }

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

    pub fn add_inhibitor(&mut self, surface: WlSurface) {
        let id = surface.id();
        self.inhibiting_surfaces
            .entry(id)
            .and_modify(|(_, count)| *count = count.saturating_add(1))
            .or_insert((surface, 1));
    }

    pub fn remove_inhibitor(&mut self, surface: &WlSurface) {
        let id = surface.id();
        if let Some((_, count)) = self.inhibiting_surfaces.get_mut(&id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.inhibiting_surfaces.remove(&id);
            }
        }
    }

    pub fn remove_surface(&mut self, surface: &WlSurface) -> bool {
        self.inhibiting_surfaces.remove(&surface.id()).is_some()
    }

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
