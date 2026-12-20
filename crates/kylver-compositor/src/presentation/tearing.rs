// SPDX-License-Identifier: MIT

use crate::state::KylverState;
use smithay::{
    reexports::{
        wayland_protocols::wp::tearing_control::v1::server::{
            wp_tearing_control_manager_v1::{self, WpTearingControlManagerV1},
            wp_tearing_control_v1::{PresentationHint, WpTearingControlV1},
        },
        wayland_server::{
            DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
            backend::{GlobalId, ObjectId},
            protocol::wl_surface::WlSurface,
        },
    },
    wayland::compositor::{Cacheable, SurfaceData, with_states},
};
use std::sync::Mutex;

/// Double-buffered per-surface tearing control state stored via Smithay [`Cacheable`].
///
/// Updates sent via `wp_tearing_control_v1::set_presentation_hint` (or reverted by
/// `wp_tearing_control_v1::destroy`) stage into `pending()` and take effect atomically on
/// `wl_surface::commit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TearingControlCachedState {
    /// Committed or pending tearing presentation hint (`Vsync` by default).
    pub hint: PresentationHint,
}

impl Default for TearingControlCachedState {
    fn default() -> Self {
        Self {
            hint: PresentationHint::Vsync,
        }
    }
}

impl Cacheable for TearingControlCachedState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        *self
    }

    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

/// Per-surface attachment lock tracking the live `wp_tearing_control_v1` resource [`ObjectId`]
/// bound to a `wl_surface` so duplicate attachments raise `tearing_control_exists` while
/// destroy-then-reattach works without a late `destroyed` hook clobbering the replacement object.
#[derive(Debug, Default)]
struct TearingControlSurfaceData {
    attached_object: Mutex<Option<ObjectId>>,
}

impl TearingControlSurfaceData {
    fn new() -> Self {
        Self {
            attached_object: Mutex::new(None),
        }
    }

    fn is_attached(&self) -> bool {
        self.attached_object
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    fn set_attached(&self, id: ObjectId) {
        let mut guard = self
            .attached_object
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(id);
    }

    fn clear_if_matching(&self, id: &ObjectId) -> bool {
        let mut guard = self
            .attached_object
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

/// Server global state for `wp_tearing_control_manager_v1` (version 1).
#[derive(Debug)]
pub struct TearingControlState {
    global: GlobalId,
}

impl TearingControlState {
    /// Registers a new `wp_tearing_control_manager_v1` global on `display`.
    #[must_use]
    pub fn new<D>(display: &DisplayHandle) -> Self
    where
        D: GlobalDispatch<WpTearingControlManagerV1, ()>
            + Dispatch<WpTearingControlManagerV1, ()>
            + Dispatch<WpTearingControlV1, Weak<WlSurface>>
            + 'static,
    {
        let global = display.create_global::<D, WpTearingControlManagerV1, ()>(1, ());
        Self { global }
    }

    /// Returns the registered `wp_tearing_control_manager_v1` [`GlobalId`].
    #[must_use]
    pub fn global(&self) -> GlobalId {
        self.global.clone()
    }
}

/// Returns the committed `wp_tearing_control_v1::PresentationHint` for `surface` (`Vsync` when
/// unset).
#[must_use]
pub fn surface_presentation_hint(surface: &WlSurface) -> PresentationHint {
    with_states(surface, |states| {
        states
            .cached_state
            .get::<TearingControlCachedState>()
            .current()
            .hint
    })
}

/// Returns `true` when `surface` has committed `wp_tearing_control_v1::PresentationHint::Async`.
#[must_use]
pub fn surface_wants_async_flip(surface: &WlSurface) -> bool {
    surface_presentation_hint(surface) == PresentationHint::Async
}

pub(super) fn attach(
    manager: &WpTearingControlManagerV1,
    id: New<WpTearingControlV1>,
    surface: &WlSurface,
    data_init: &mut DataInit<'_, KylverState>,
) {
    let already_attached = with_states(surface, |states| {
        states
            .data_map
            .insert_if_missing_threadsafe(TearingControlSurfaceData::new);
        states
            .data_map
            .get::<TearingControlSurfaceData>()
            .is_some_and(TearingControlSurfaceData::is_attached)
    });
    if already_attached {
        manager.post_error(
            wp_tearing_control_manager_v1::Error::TearingControlExists,
            "wl_surface already has a wp_tearing_control_v1 object attached",
        );
    } else {
        let obj = data_init.init(id, surface.downgrade());
        let obj_id = obj.id();
        with_states(surface, |states| {
            if let Some(data) = states.data_map.get::<TearingControlSurfaceData>() {
                data.set_attached(obj_id);
            }
        });
    }
}

fn stage_hint(states: &SurfaceData, hint: PresentationHint) {
    states
        .cached_state
        .get::<TearingControlCachedState>()
        .pending()
        .hint = hint;
}

pub(super) fn set_hint(data: &Weak<WlSurface>, hint: PresentationHint) {
    if let Ok(surface) = data.upgrade() {
        with_states(&surface, |states| stage_hint(states, hint));
    }
}

pub(super) enum DetachReason {
    DestroyRequest,
    ResourceDestroyed,
}

pub(super) fn detach(resource: &WpTearingControlV1, data: &Weak<WlSurface>, reason: DetachReason) {
    let Ok(surface) = data.upgrade() else {
        return;
    };
    let obj_id = resource.id();
    with_states(&surface, |states| {
        let cleared = states
            .data_map
            .get::<TearingControlSurfaceData>()
            .is_some_and(|surface_data| surface_data.clear_if_matching(&obj_id));
        // An explicit destroy always stages Vsync. A late destruction callback must
        // leave the replacement object's pending hint alone.
        if cleared || matches!(reason, DetachReason::DestroyRequest) {
            stage_hint(states, PresentationHint::Vsync);
        }
    });
}
