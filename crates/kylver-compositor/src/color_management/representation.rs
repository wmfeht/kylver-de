// SPDX-License-Identifier: MIT

//! RGB-only `wp_color_representation_manager_v1` and `wp_color_representation_surface_v1`
//! dispatch handlers.

use smithay::{
    reexports::{
        wayland_protocols::wp::color_representation::v1::server::{
            wp_color_representation_manager_v1::{
                self, Error as ReprManagerError, WpColorRepresentationManagerV1,
            },
            wp_color_representation_surface_v1::{
                self, AlphaMode, Coefficients, Error as ReprSurfaceError, Range,
                WpColorRepresentationSurfaceV1,
            },
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
            backend::ObjectId, protocol::wl_surface::WlSurface,
        },
    },
    wayland::compositor::with_states,
};

use crate::state::KylverState;

use super::{
    ReprSurfaceRecord,
    types::{
        ColorRepresentationSurfaceCachedState, SurfaceAlphaMode, SurfaceColorRange,
        SurfaceColorRepresentation, surface_object_id,
    },
};

/// User data attached to each `wp_color_representation_surface_v1`.
#[derive(Clone, Debug)]
pub struct ColorReprSurfaceData {
    /// Backing `wl_surface` object ID.
    pub surface_id: ObjectId,
    /// Backing `wl_surface` handle for double-buffered cached state writes.
    pub surface: WlSurface,
}

impl GlobalDispatch<WpColorRepresentationManagerV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<WpColorRepresentationManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let mgr = data_init.init(resource, ());
        mgr.supported_alpha_mode(AlphaMode::PremultipliedElectrical);
        mgr.supported_alpha_mode(AlphaMode::PremultipliedOptical);
        mgr.supported_alpha_mode(AlphaMode::Straight);
        mgr.supported_coefficients_and_ranges(Coefficients::Identity, Range::Full);
        mgr.supported_coefficients_and_ranges(Coefficients::Identity, Range::Limited);
        mgr.done();
    }
}

impl Dispatch<WpColorRepresentationManagerV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpColorRepresentationManagerV1,
        request: wp_color_representation_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_color_representation_manager_v1::Request::Destroy => {}
            wp_color_representation_manager_v1::Request::GetSurface { id, surface } => {
                let surface_id = surface_object_id(&surface);
                let exists = state
                    .color_management
                    .repr_by_wl
                    .get(&surface_id)
                    .is_some_and(|rec| rec.resource.is_alive());
                let res = data_init.init(
                    id,
                    ColorReprSurfaceData {
                        surface_id: surface_id.clone(),
                        surface,
                    },
                );
                if exists {
                    resource.post_error(
                        ReprManagerError::SurfaceExists,
                        "wp_color_representation_surface_v1 already exists for this wl_surface",
                    );
                    return;
                }
                state.color_management.repr_by_wl.insert(
                    surface_id,
                    ReprSurfaceRecord {
                        resource: res,
                        inert: false,
                    },
                );
            }
            _ => {}
        }
    }
}

fn update_repr_pending(
    state: &mut KylverState,
    surface: &WlSurface,
    mutate: impl FnOnce(&mut SurfaceColorRepresentation),
) {
    let rev = state.color_management.next_surface_rev();
    with_states(surface, |states| {
        let mut guard = states
            .cached_state
            .get::<ColorRepresentationSurfaceCachedState>();
        let pending = guard.pending();
        mutate(&mut pending.representation);
        pending.dirty_seq = rev;
    });
}

impl Dispatch<WpColorRepresentationSurfaceV1, ColorReprSurfaceData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpColorRepresentationSurfaceV1,
        request: wp_color_representation_surface_v1::Request,
        data: &ColorReprSurfaceData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let is_inert = state
            .color_management
            .repr_by_wl
            .get(&data.surface_id)
            .is_some_and(|rec| rec.inert);
        match request {
            wp_color_representation_surface_v1::Request::Destroy => {
                state.color_management.repr_by_wl.remove(&data.surface_id);
                if !is_inert {
                    update_repr_pending(state, &data.surface, |repr| {
                        *repr = SurfaceColorRepresentation::default();
                    });
                }
            }
            wp_color_representation_surface_v1::Request::SetAlphaMode { alpha_mode } => {
                if is_inert {
                    resource.post_error(
                        ReprSurfaceError::Inert,
                        "wl_surface for wp_color_representation_surface_v1 was destroyed",
                    );
                    return;
                }
                let mapped = match alpha_mode {
                    WEnum::Value(AlphaMode::PremultipliedElectrical) => {
                        SurfaceAlphaMode::PremultipliedElectrical
                    }
                    WEnum::Value(AlphaMode::PremultipliedOptical) => {
                        SurfaceAlphaMode::PremultipliedOptical
                    }
                    WEnum::Value(AlphaMode::Straight) => SurfaceAlphaMode::Straight,
                    _ => {
                        resource.post_error(ReprSurfaceError::AlphaMode, "unsupported alpha mode");
                        return;
                    }
                };
                update_repr_pending(state, &data.surface, |repr| repr.alpha_mode = mapped);
            }
            wp_color_representation_surface_v1::Request::SetCoefficientsAndRange {
                coefficients,
                range,
            } => {
                if is_inert {
                    resource.post_error(
                        ReprSurfaceError::Inert,
                        "wl_surface for wp_color_representation_surface_v1 was destroyed",
                    );
                    return;
                }
                let mapped_range = match (coefficients, range) {
                    (WEnum::Value(Coefficients::Identity), WEnum::Value(Range::Full)) => {
                        SurfaceColorRange::Full
                    }
                    (WEnum::Value(Coefficients::Identity), WEnum::Value(Range::Limited)) => {
                        SurfaceColorRange::Limited
                    }
                    _ => {
                        resource.post_error(
                            ReprSurfaceError::Coefficients,
                            "only (identity, full) and (identity, limited) are supported",
                        );
                        return;
                    }
                };
                update_repr_pending(state, &data.surface, |repr| repr.range = mapped_range);
            }
            wp_color_representation_surface_v1::Request::SetChromaLocation { chroma_location } => {
                if is_inert {
                    resource.post_error(
                        ReprSurfaceError::Inert,
                        "wl_surface for wp_color_representation_surface_v1 was destroyed",
                    );
                    return;
                }
                let raw = match chroma_location {
                    WEnum::Value(loc) => loc as u32,
                    WEnum::Unknown(v) => v,
                };
                if !(1..=6).contains(&raw) {
                    resource.post_error(
                        ReprSurfaceError::ChromaLocation,
                        "invalid chroma location enum value",
                    );
                    return;
                }
                // Valid `type_0..=type_5` incompatibility with RGB buffers is deferred to commit.
                update_repr_pending(state, &data.surface, |repr| {
                    repr.chroma_location = Some(raw);
                });
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client_id: smithay::reexports::wayland_server::backend::ClientId,
        resource: &WpColorRepresentationSurfaceV1,
        data: &ColorReprSurfaceData,
    ) {
        let should_remove = state
            .color_management
            .repr_by_wl
            .get(&data.surface_id)
            .is_some_and(|rec| rec.resource == *resource);
        if should_remove {
            state.color_management.repr_by_wl.remove(&data.surface_id);
        }
    }
}
