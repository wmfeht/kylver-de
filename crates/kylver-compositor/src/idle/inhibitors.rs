// SPDX-License-Identifier: MIT

use super::{IdleTracker, KylverState};
use kylver_protocol::wayland::server::{
    kylver_portal_bridge_manager_v1::InhibitFlag, kylver_portal_inhibit_v1::KylverPortalInhibitV1,
};
use smithay::{
    reexports::wayland_server::{
        DisplayHandle, Resource,
        backend::{ClientId, ObjectId},
        protocol::wl_surface::WlSurface,
    },
    utils::IsAlive,
    wayland::idle_inhibit::IdleInhibitHandler,
};
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct PortalInhibitorEntry {
    pub resource: KylverPortalInhibitV1,
    pub app_id: String,
    pub reason: String,
    pub flags: u32,
}

impl PortalInhibitorEntry {
    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.resource.is_alive()
    }

    #[must_use]
    pub const fn blocks_idle(&self) -> bool {
        (self.flags & (InhibitFlag::Idle as u32 | InhibitFlag::Suspend as u32)) != 0
    }

    #[must_use]
    pub fn display_label(&self) -> &str {
        let trimmed = self.app_id.trim();
        if trimmed.is_empty() {
            "Portal app"
        } else {
            trimmed
        }
    }
}

impl IdleTracker {
    #[must_use]
    pub fn inhibitor_surface_count(&self) -> usize {
        self.inhibiting_surfaces.len()
    }

    #[must_use]
    pub fn portal_inhibitor_count(&self) -> usize {
        self.portal_inhibitors.len()
    }

    #[must_use]
    pub fn total_inhibitor_count(&self) -> usize {
        let surface_count: usize = self
            .inhibiting_surfaces
            .values()
            .map(|(_, count)| *count)
            .sum();
        surface_count.saturating_add(self.portal_inhibitors.len())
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

    pub fn add_portal_inhibitor(&mut self, id: ObjectId, entry: PortalInhibitorEntry) {
        self.portal_inhibitors.insert(id, entry);
    }

    pub fn remove_portal_inhibitor(&mut self, id: &ObjectId) -> bool {
        self.portal_inhibitors.remove(id).is_some()
    }

    #[must_use]
    pub fn portal_inhibit_flags(&self) -> u32 {
        self.portal_inhibitors
            .values()
            .filter(|entry| entry.is_alive())
            .fold(0_u32, |acc, entry| acc | entry.flags)
    }

    #[must_use]
    pub fn has_portal_idle_inhibitor(&self) -> bool {
        (self.portal_inhibit_flags() & InhibitFlag::Idle as u32) != 0
    }

    #[must_use]
    pub fn has_portal_suspend_inhibitor(&self) -> bool {
        (self.portal_inhibit_flags() & InhibitFlag::Suspend as u32) != 0
    }

    #[must_use]
    pub fn has_portal_logout_inhibitor(&self) -> bool {
        (self.portal_inhibit_flags() & InhibitFlag::Logout as u32) != 0
    }

    #[must_use]
    pub fn has_portal_user_switch_inhibitor(&self) -> bool {
        (self.portal_inhibit_flags() & InhibitFlag::UserSwitch as u32) != 0
    }

    #[must_use]
    pub fn portal_blocks_idle(&self) -> bool {
        (self.portal_inhibit_flags() & (InhibitFlag::Idle as u32 | InhibitFlag::Suspend as u32))
            != 0
    }

    #[must_use]
    pub fn portal_inhibitor_labels(&self) -> Vec<String> {
        let mut labels: Vec<String> = self
            .portal_inhibitors
            .values()
            .filter(|entry| entry.is_alive() && entry.blocks_idle())
            .map(|entry| entry.display_label().to_owned())
            .collect();
        labels.sort_unstable();
        labels.dedup();
        labels
    }

    pub fn prune_dead_inhibitors(&mut self) -> usize {
        let surfaces_before = self.inhibiting_surfaces.len();
        self.inhibiting_surfaces
            .retain(|_, (surface, count)| *count > 0 && surface.is_alive() && surface.alive());
        let portals_before = self.portal_inhibitors.len();
        self.portal_inhibitors.retain(|_, entry| entry.is_alive());
        surfaces_before
            .saturating_sub(self.inhibiting_surfaces.len())
            .saturating_add(portals_before.saturating_sub(self.portal_inhibitors.len()))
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
