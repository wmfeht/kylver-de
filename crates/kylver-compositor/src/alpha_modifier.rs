// SPDX-License-Identifier: MIT

use std::sync::Mutex;

use smithay::{
    reexports::{
        wayland_protocols::wp::alpha_modifier::v1::server::{
            wp_alpha_modifier_surface_v1::{self, WpAlphaModifierSurfaceV1},
            wp_alpha_modifier_v1::{self, WpAlphaModifierV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
            backend::{ClientId, GlobalId, ObjectId},
            protocol::wl_surface::WlSurface,
        },
    },
    wayland::compositor::{Cacheable, SurfaceData, with_states},
};

use crate::state::KylverState;

#[derive(Debug, Default)]
struct AlphaModifierObjectMarker(Mutex<Option<ObjectId>>);

impl AlphaModifierObjectMarker {
    fn is_attached(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    fn set(&self, id: ObjectId) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(id);
    }

    fn clear_if_matches(&self, id: &ObjectId) -> bool {
        let mut guard = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.as_ref() == Some(id) {
            *guard = None;
            true
        } else {
            false
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct AlphaModifierCachedState {
    pub multiplier: Option<u32>,
    explicit_commit: bool,
    apply_on_merge: bool,
}

impl Cacheable for AlphaModifierCachedState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        // Smithay's `commit_sync_surface_tree` calls `Cacheable::commit` on
        // synchronized subsurfaces during a parent commit even when the child
        // never issued `wl_surface.commit`; only explicit child commits apply.
        if !std::mem::take(&mut self.explicit_commit) {
            return Self {
                multiplier: None,
                explicit_commit: false,
                apply_on_merge: false,
            };
        }
        Self {
            multiplier: self.multiplier,
            explicit_commit: false,
            apply_on_merge: true,
        }
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        if self.apply_on_merge {
            into.multiplier = self.multiplier;
            into.apply_on_merge = true;
        }
    }
}

#[derive(Debug)]
pub struct AlphaModifierState {
    global: GlobalId,
}

impl AlphaModifierState {
    #[must_use]
    pub fn new(display: &DisplayHandle) -> Self {
        // Standard Wayland protocol: exposed to all clients including sandboxes.
        let global = display.create_global::<KylverState, WpAlphaModifierV1, ()>(1, ());
        Self { global }
    }

    #[must_use]
    pub fn global(&self) -> GlobalId {
        self.global.clone()
    }
}

#[must_use]
pub fn multiplier_u32_to_f32(value: u32) -> f32 {
    (f64::from(value) / f64::from(u32::MAX)).clamp(0.0, 1.0) as f32
}

#[must_use]
pub fn multiply_opacity(base: f32, factor: f32) -> f32 {
    let base_clamped = if base.is_finite() {
        base.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let factor_clamped = if factor.is_finite() {
        factor.clamp(0.0, 1.0)
    } else {
        1.0
    };
    (base_clamped * factor_clamped).clamp(0.0, 1.0)
}

pub fn mark_pending_explicit_commit(states: &SurfaceData) {
    if states.data_map.get::<AlphaModifierObjectMarker>().is_none() {
        return;
    }
    states
        .cached_state
        .get::<AlphaModifierCachedState>()
        .pending()
        .explicit_commit = true;
}

#[must_use]
pub fn has_pending_alpha_modifier_dirty(states: &SurfaceData) -> bool {
    if states.data_map.get::<AlphaModifierObjectMarker>().is_none() {
        return false;
    }
    let mut cached = states.cached_state.get::<AlphaModifierCachedState>();
    let current = cached.current().multiplier.unwrap_or(u32::MAX);
    let pending = cached.pending().multiplier.unwrap_or(u32::MAX);
    pending != current
}

#[must_use]
pub fn states_alpha_multiplier(states: &SurfaceData) -> f32 {
    if states.data_map.get::<AlphaModifierObjectMarker>().is_none() {
        return 1.0;
    }
    states
        .cached_state
        .get::<AlphaModifierCachedState>()
        .current()
        .multiplier
        .map_or(1.0, multiplier_u32_to_f32)
}

#[must_use]
pub fn surface_alpha_multiplier(surface: &WlSurface) -> f32 {
    with_states(surface, states_alpha_multiplier)
}

#[cfg(test)]
pub(crate) fn set_test_alpha_multiplier(surface: &WlSurface, multiplier: Option<u32>) {
    with_states(surface, |states| {
        states
            .data_map
            .insert_if_missing_threadsafe(AlphaModifierObjectMarker::default);
        states
            .cached_state
            .get::<AlphaModifierCachedState>()
            .current()
            .multiplier = multiplier;
    });
}

#[must_use]
pub fn states_has_non_opaque_alpha_modifier(states: &SurfaceData) -> bool {
    states_alpha_multiplier(states) < 1.0
}

fn detach_and_queue_reset(resource: &WpAlphaModifierSurfaceV1, data: &Weak<WlSurface>) {
    let Ok(surface) = data.upgrade() else {
        return;
    };
    let obj_id = resource.id();
    with_states(&surface, |states| {
        let cleared_owner = states
            .data_map
            .get::<AlphaModifierObjectMarker>()
            .is_some_and(|marker| marker.clear_if_matches(&obj_id));
        if cleared_owner {
            states
                .cached_state
                .get::<AlphaModifierCachedState>()
                .pending()
                .multiplier = None;
        }
    });
}

impl GlobalDispatch<WpAlphaModifierV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<WpAlphaModifierV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<WpAlphaModifierV1, ()> for KylverState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        manager: &WpAlphaModifierV1,
        request: wp_alpha_modifier_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_alpha_modifier_v1::Request::GetSurface { id, surface } => {
                let already_exists = with_states(&surface, |states| {
                    states
                        .data_map
                        .insert_if_missing_threadsafe(AlphaModifierObjectMarker::default);
                    states
                        .data_map
                        .get::<AlphaModifierObjectMarker>()
                        .is_some_and(AlphaModifierObjectMarker::is_attached)
                });
                if already_exists {
                    manager.post_error(
                        wp_alpha_modifier_v1::Error::AlreadyConstructed,
                        "wl_surface already has a wp_alpha_modifier_surface_v1 object associated",
                    );
                    return;
                }
                let modifier = data_init.init(id, surface.downgrade());
                let modifier_id = modifier.id();
                with_states(&surface, |states| {
                    if let Some(marker) = states.data_map.get::<AlphaModifierObjectMarker>() {
                        marker.set(modifier_id);
                    }
                });
            }
            wp_alpha_modifier_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<WpAlphaModifierSurfaceV1, Weak<WlSurface>> for KylverState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &WpAlphaModifierSurfaceV1,
        request: wp_alpha_modifier_surface_v1::Request,
        data: &Weak<WlSurface>,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_alpha_modifier_surface_v1::Request::SetMultiplier { factor } => {
                let Ok(surface) = data.upgrade() else {
                    resource.post_error(
                        wp_alpha_modifier_surface_v1::Error::NoSurface,
                        "the wl_surface associated with this wp_alpha_modifier_surface_v1 object has been destroyed",
                    );
                    return;
                };
                with_states(&surface, |states| {
                    states
                        .cached_state
                        .get::<AlphaModifierCachedState>()
                        .pending()
                        .multiplier = Some(factor);
                });
            }
            wp_alpha_modifier_surface_v1::Request::Destroy => {
                if data.upgrade().is_err() {
                    resource.post_error(
                        wp_alpha_modifier_surface_v1::Error::NoSurface,
                        "the wl_surface associated with this wp_alpha_modifier_surface_v1 object has been destroyed",
                    );
                    return;
                }
                detach_and_queue_reset(resource, data);
            }
            _ => {}
        }
    }

    fn destroyed(
        _state: &mut Self,
        _client: ClientId,
        resource: &WpAlphaModifierSurfaceV1,
        data: &Weak<WlSurface>,
    ) {
        detach_and_queue_reset(resource, data);
    }
}
