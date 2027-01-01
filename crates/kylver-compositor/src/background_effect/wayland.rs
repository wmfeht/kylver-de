// SPDX-License-Identifier: MIT

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

use kylver_core::Rect;
use smithay::{
    reexports::{
        wayland_protocols::ext::background_effect::v1::server::{
            ext_background_effect_manager_v1::{self, Capability, ExtBackgroundEffectManagerV1},
            ext_background_effect_surface_v1::{self, ExtBackgroundEffectSurfaceV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
            backend::{ClientId, GlobalId, ObjectId},
            protocol::wl_surface::WlSurface,
        },
    },
    wayland::compositor::{
        Cacheable, RegionAttributes, SurfaceData, get_region_attributes, with_states,
    },
};

use crate::state::KylverState;

use super::region::{cap_raw_region_attributes, region_attrs_eq, resolve_clipped_region_rects};

#[derive(Debug, Default)]
struct BackgroundEffectObjectMarker(Mutex<Option<ObjectId>>);

impl BackgroundEffectObjectMarker {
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
}

#[derive(Debug, Clone, Copy)]
struct BackgroundEffectSurfaceId(u64);

type NormalizedBlurRects = ((i32, i32), Arc<[Rect]>);

#[derive(Debug, Default, Clone)]
pub struct BackgroundEffectCachedState {
    pub blur_region: Option<Arc<RegionAttributes>>,
    normalized_rects: Option<NormalizedBlurRects>,
    explicit_commit: bool,
    apply_on_merge: bool,
}

impl Cacheable for BackgroundEffectCachedState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        // Smithay's `commit_sync_surface_tree` calls `Cacheable::commit` on
        // synchronized subsurfaces during a parent commit even when the child
        // never issued `wl_surface.commit`; only explicit child commits apply.
        if !std::mem::take(&mut self.explicit_commit) {
            return Self {
                blur_region: None,
                normalized_rects: None,
                explicit_commit: false,
                apply_on_merge: false,
            };
        }
        Self {
            blur_region: self.blur_region.clone(),
            normalized_rects: None,
            explicit_commit: false,
            apply_on_merge: true,
        }
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        if self.apply_on_merge {
            if !region_attrs_eq(into.blur_region.as_deref(), self.blur_region.as_deref()) {
                into.normalized_rects = None;
            }
            into.blur_region = self.blur_region;
            into.apply_on_merge = true;
        }
    }
}

pub fn mark_pending_explicit_commit(states: &SurfaceData) {
    if states.data_map.get::<BackgroundEffectSurfaceId>().is_none() {
        return;
    }
    states
        .cached_state
        .get::<BackgroundEffectCachedState>()
        .pending()
        .explicit_commit = true;
}

#[derive(Debug)]
pub struct BackgroundEffectState {
    global: GlobalId,
    managers: Vec<Weak<ExtBackgroundEffectManagerV1>>,
    last_capabilities: Option<Capability>,
    next_effect_id: AtomicU64,
}

impl BackgroundEffectState {
    #[must_use]
    pub fn new(display: &DisplayHandle) -> Self {
        // Standard Wayland protocol: exposed to all clients including sandboxes.
        let global = display.create_global::<KylverState, ExtBackgroundEffectManagerV1, ()>(1, ());
        Self {
            global,
            managers: Vec::new(),
            last_capabilities: None,
            next_effect_id: AtomicU64::new(1),
        }
    }

    #[must_use]
    pub fn global(&self) -> GlobalId {
        self.global.clone()
    }

    fn allocate_effect_id(&self) -> u64 {
        self.next_effect_id.fetch_add(1, Ordering::Relaxed)
    }

    fn track_manager(&mut self, manager: &ExtBackgroundEffectManagerV1, caps: Capability) {
        self.managers.retain(|weak| weak.upgrade().is_ok());
        self.managers.push(manager.downgrade());
        self.last_capabilities = Some(caps);
    }

    fn remove_manager(&mut self, id: &ObjectId) {
        self.managers
            .retain(|weak| weak.upgrade().is_ok_and(|mgr| mgr.id() != *id));
    }

    fn broadcast_capabilities_if_changed(&mut self, next: Capability) {
        let changed = self.last_capabilities != Some(next);
        self.last_capabilities = Some(next);
        if !changed {
            self.managers.retain(|weak| weak.upgrade().is_ok());
            return;
        }
        self.managers.retain(|weak| {
            let Ok(manager) = weak.upgrade() else {
                return false;
            };
            manager.capabilities(next);
            true
        });
    }
}

#[must_use]
pub fn has_pending_blur_region_dirty(states: &SurfaceData) -> bool {
    if states.data_map.get::<BackgroundEffectSurfaceId>().is_none() {
        return false;
    }
    let mut cached = states.cached_state.get::<BackgroundEffectCachedState>();
    let current = cached.current().blur_region.clone();
    let pending = cached.pending().blur_region.as_deref();
    !region_attrs_eq(pending, current.as_deref())
}

#[must_use]
pub fn states_blur_rects_and_id(
    states: &SurfaceData,
    surface_size: (i32, i32),
) -> Option<(u64, Arc<[Rect]>)> {
    let effect_id = states.data_map.get::<BackgroundEffectSurfaceId>()?.0;
    let rects = {
        let mut cached = states.cached_state.get::<BackgroundEffectCachedState>();
        let current = cached.current();
        let region = Arc::clone(current.blur_region.as_ref()?);
        if let Some((cached_size, cached_rects)) = &current.normalized_rects
            && *cached_size == surface_size
        {
            Arc::clone(cached_rects)
        } else {
            let resolved: Arc<[Rect]> = resolve_clipped_region_rects(&region, surface_size).into();
            current.normalized_rects = Some((surface_size, Arc::clone(&resolved)));
            resolved
        }
    };
    (!rects.is_empty()).then_some((effect_id, rects))
}

#[must_use]
pub fn states_have_effective_blur_region(states: &SurfaceData, surface_size: (i32, i32)) -> bool {
    states_blur_rects_and_id(states, surface_size).is_some()
}

#[must_use]
pub fn surface_blur_rects_and_id(
    surface: &WlSurface,
    surface_size: (i32, i32),
) -> Option<(u64, Arc<[Rect]>)> {
    with_states(surface, |states| {
        states_blur_rects_and_id(states, surface_size)
    })
}

#[must_use]
pub fn surface_has_effective_blur_region(surface: &WlSurface, surface_size: (i32, i32)) -> bool {
    surface_blur_rects_and_id(surface, surface_size).is_some()
}

#[cfg(test)]
pub(crate) fn set_test_blur_region(surface: &WlSurface, effect_id: u64, attrs: RegionAttributes) {
    with_states(surface, |states| {
        states
            .data_map
            .insert_if_missing_threadsafe(|| BackgroundEffectSurfaceId(effect_id));
        let mut cached = states.cached_state.get::<BackgroundEffectCachedState>();
        let current = cached.current();
        current.blur_region = Some(Arc::new(attrs));
        current.normalized_rects = None;
    });
}

fn ensure_surface_effect_id(surface: &WlSurface, state: &BackgroundEffectState) {
    with_states(surface, |states| {
        states
            .data_map
            .insert_if_missing_threadsafe(|| BackgroundEffectSurfaceId(state.allocate_effect_id()));
    });
}

fn detach_and_queue_clear(resource: &ExtBackgroundEffectSurfaceV1, data: &Weak<WlSurface>) {
    let Ok(surface) = data.upgrade() else {
        return;
    };
    let obj_id = resource.id();
    with_states(&surface, |states| {
        let cleared_owner = states
            .data_map
            .get::<BackgroundEffectObjectMarker>()
            .is_some_and(|marker| {
                let mut guard = marker
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if guard.as_ref() == Some(&obj_id) {
                    *guard = None;
                    true
                } else {
                    false
                }
            });
        if cleared_owner {
            let mut cached = states.cached_state.get::<BackgroundEffectCachedState>();
            let pending = cached.pending();
            pending.blur_region = None;
            pending.normalized_rects = None;
        }
    });
}

impl KylverState {
    #[must_use]
    pub fn current_background_effect_capabilities(&self) -> Capability {
        if self.client_backdrop_blur_px() > 0 {
            Capability::Blur
        } else {
            Capability::empty()
        }
    }

    pub fn sync_background_effect_capabilities(&mut self) {
        let caps = self.current_background_effect_capabilities();
        self.background_effect
            .broadcast_capabilities_if_changed(caps);
    }
}

impl GlobalDispatch<ExtBackgroundEffectManagerV1, ()> for KylverState {
    fn bind(
        state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<ExtBackgroundEffectManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        let caps = state.current_background_effect_capabilities();
        manager.capabilities(caps);
        state.background_effect.track_manager(&manager, caps);
    }
}

impl Dispatch<ExtBackgroundEffectManagerV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        manager: &ExtBackgroundEffectManagerV1,
        request: ext_background_effect_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_background_effect_manager_v1::Request::GetBackgroundEffect { id, surface } => {
                let already_exists = with_states(&surface, |states| {
                    states
                        .data_map
                        .insert_if_missing_threadsafe(BackgroundEffectObjectMarker::default);
                    states
                        .data_map
                        .get::<BackgroundEffectObjectMarker>()
                        .is_some_and(BackgroundEffectObjectMarker::is_attached)
                });
                if already_exists {
                    manager.post_error(
                        ext_background_effect_manager_v1::Error::BackgroundEffectExists,
                        "wl_surface already has an ext_background_effect_surface_v1 object associated",
                    );
                    return;
                }
                ensure_surface_effect_id(&surface, &state.background_effect);
                let effect = data_init.init(id, surface.downgrade());
                let effect_id = effect.id();
                with_states(&surface, |states| {
                    if let Some(marker) = states.data_map.get::<BackgroundEffectObjectMarker>() {
                        marker.set(effect_id);
                    }
                });
            }
            ext_background_effect_manager_v1::Request::Destroy => {
                state.background_effect.remove_manager(&manager.id());
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        manager: &ExtBackgroundEffectManagerV1,
        _data: &(),
    ) {
        state.background_effect.remove_manager(&manager.id());
    }
}

impl Dispatch<ExtBackgroundEffectSurfaceV1, Weak<WlSurface>> for KylverState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &ExtBackgroundEffectSurfaceV1,
        request: ext_background_effect_surface_v1::Request,
        data: &Weak<WlSurface>,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_background_effect_surface_v1::Request::SetBlurRegion { region } => {
                let Ok(surface) = data.upgrade() else {
                    resource.post_error(
                        ext_background_effect_surface_v1::Error::SurfaceDestroyed,
                        "the surface associated with this ext_background_effect_surface_v1 object has been destroyed",
                    );
                    return;
                };
                let copied = region
                    .as_ref()
                    .map(get_region_attributes)
                    .filter(|attrs| !attrs.rects.is_empty())
                    .map(cap_raw_region_attributes)
                    .map(Arc::new);
                with_states(&surface, |states| {
                    let mut cached = states.cached_state.get::<BackgroundEffectCachedState>();
                    let pending = cached.pending();
                    pending.blur_region = copied;
                    pending.normalized_rects = None;
                });
            }
            ext_background_effect_surface_v1::Request::Destroy => {
                detach_and_queue_clear(resource, data);
            }
            _ => {}
        }
    }

    fn destroyed(
        _state: &mut Self,
        _client: ClientId,
        resource: &ExtBackgroundEffectSurfaceV1,
        data: &Weak<WlSurface>,
    ) {
        detach_and_queue_clear(resource, data);
    }
}
