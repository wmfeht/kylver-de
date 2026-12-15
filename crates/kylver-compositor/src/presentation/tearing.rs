use smithay::{
    reexports::{
        wayland_protocols::wp::tearing_control::v1::server::{
            wp_tearing_control_manager_v1::WpTearingControlManagerV1,
            wp_tearing_control_v1::{PresentationHint, WpTearingControlV1},
        },
        wayland_server::{
            Dispatch, DisplayHandle, GlobalDispatch, Weak,
            backend::{GlobalId, ObjectId},
            protocol::wl_surface::WlSurface,
        },
    },
    wayland::compositor::{Cacheable, with_states},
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
pub(super) struct TearingControlSurfaceData {
    attached_object: Mutex<Option<ObjectId>>,
}

impl TearingControlSurfaceData {
    pub(super) fn new() -> Self {
        Self {
            attached_object: Mutex::new(None),
        }
    }

    pub(super) fn is_attached(&self) -> bool {
        self.attached_object
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    pub(super) fn set_attached(&self, id: ObjectId) {
        let mut guard = self
            .attached_object
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(id);
    }

    pub(super) fn clear_if_matching(&self, id: &ObjectId) -> bool {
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
