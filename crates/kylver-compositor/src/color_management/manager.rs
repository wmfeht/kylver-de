// SPDX-License-Identifier: MIT

//! `wp_color_manager_v1` (v1–v3), `wp_color_management_output_v1`,
//! `wp_color_management_surface_v1`, and `wp_color_management_surface_feedback_v1` handlers.

use smithay::{
    output::WeakOutput,
    reexports::{
        wayland_protocols::wp::color_management::v1::server::{
            wp_color_management_output_v1::{self, WpColorManagementOutputV1},
            wp_color_management_surface_feedback_v1::{
                self, Error as FeedbackError, WpColorManagementSurfaceFeedbackV1,
            },
            wp_color_management_surface_v1::{
                self, Error as SurfaceError, WpColorManagementSurfaceV1,
            },
            wp_color_manager_v1::{
                self, Error as ManagerError, Feature, Primaries, RenderIntent, TransferFunction,
                WpColorManagerV1,
            },
            wp_image_description_v1::Cause as ImageDescCause,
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
    ColorFeedbackRecord, ColorOutputRecord, ColorSurfaceRecord,
    image_desc::{
        ImageDescCreatorData, ImageDescData, ImageDescState, init_failed_desc, init_ready_desc,
        windows_bt2100_desc, windows_scrgb_desc,
    },
    types::{
        ColorManagementSurfaceCachedState, SurfaceColorDescription, SurfaceColorRenderIntent,
        surface_object_id,
    },
};

/// User data attached to each `wp_color_management_output_v1` resource.
#[derive(Clone, Copy, Debug)]
pub struct ColorOutputData {
    /// Handle key in `ColorManagementState::outputs`.
    pub record_id: u64,
}

/// User data attached to each `wp_color_management_surface_v1` resource.
#[derive(Clone, Debug)]
pub struct ColorSurfaceData {
    /// Backing `wl_surface` object ID.
    pub surface_id: ObjectId,
    /// Backing `wl_surface` handle for pending state writes.
    pub surface: WlSurface,
}

/// User data attached to each `wp_color_management_surface_feedback_v1` resource.
#[derive(Clone, Debug)]
pub struct ColorFeedbackData {
    /// Handle key in `ColorManagementState::feedbacks`.
    pub record_id: u64,
    /// Backing `wl_surface` handle.
    pub surface: WlSurface,
}

impl GlobalDispatch<WpColorManagerV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<WpColorManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        advertise_manager_capabilities(&manager);
    }
}

fn advertise_manager_capabilities(manager: &WpColorManagerV1) {
    let version = manager.version();
    manager.supported_intent(RenderIntent::Perceptual);
    manager.supported_intent(RenderIntent::Relative);
    manager.supported_intent(RenderIntent::RelativeBpc);

    manager.supported_feature(Feature::Parametric);
    manager.supported_feature(Feature::SetPrimaries);
    manager.supported_feature(Feature::SetTfPower);
    manager.supported_feature(Feature::SetLuminances);
    manager.supported_feature(Feature::SetMasteringDisplayPrimaries);
    manager.supported_feature(Feature::ExtendedTargetVolume);
    manager.supported_feature(Feature::WindowsScrgb);
    if version >= 3 {
        manager.supported_feature(Feature::WindowsBt2100);
    }

    if version == 1 {
        manager.supported_tf_named(TransferFunction::Srgb);
    } else {
        // v2+ deprecates `srgb` in favor of `compound_power_2_4` and adds `bt1886`.
        manager.supported_tf_named(TransferFunction::CompoundPower24);
        manager.supported_tf_named(TransferFunction::Bt1886);
    }
    manager.supported_tf_named(TransferFunction::Gamma22);
    manager.supported_tf_named(TransferFunction::ExtLinear);
    manager.supported_tf_named(TransferFunction::St2084Pq);
    manager.supported_tf_named(TransferFunction::Hlg);

    manager.supported_primaries_named(Primaries::Srgb);
    manager.supported_primaries_named(Primaries::Bt2020);
    manager.supported_primaries_named(Primaries::DisplayP3);
    manager.done();
}

impl Dispatch<WpColorManagerV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpColorManagerV1,
        request: wp_color_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_color_manager_v1::Request::Destroy => {}
            wp_color_manager_v1::Request::GetOutput { id, output } => {
                let managed_info = state
                    .outputs
                    .output_by_resource(&output)
                    .filter(|m| m.global.is_some() && m.is_independent())
                    .map(|m| (m.id, m.wl_output.downgrade()));
                let record_id = state.color_management.alloc_record_id();
                let res = data_init.init(id, ColorOutputData { record_id });
                let (output_id, weak_output, inert) = match managed_info {
                    Some((oid, weak)) => (Some(oid), Some(weak), false),
                    None => (None, None, true),
                };
                state.color_management.outputs.insert(
                    record_id,
                    ColorOutputRecord {
                        output_id,
                        weak_output,
                        resource: res,
                        inert,
                    },
                );
            }
            wp_color_manager_v1::Request::GetSurface { id, surface } => {
                let surface_id = surface_object_id(&surface);
                let exists = state
                    .color_management
                    .surfaces_by_wl
                    .get(&surface_id)
                    .is_some_and(|rec| rec.resource.is_alive());
                let res = data_init.init(
                    id,
                    ColorSurfaceData {
                        surface_id: surface_id.clone(),
                        surface,
                    },
                );
                if exists {
                    resource.post_error(
                        ManagerError::SurfaceExists,
                        "wp_color_management_surface_v1 already exists for this wl_surface",
                    );
                    return;
                }
                state.color_management.surfaces_by_wl.insert(
                    surface_id,
                    ColorSurfaceRecord {
                        resource: res,
                        inert: false,
                    },
                );
            }
            wp_color_manager_v1::Request::GetSurfaceFeedback { id, surface } => {
                let surface_id = surface_object_id(&surface);
                let record_id = state.color_management.alloc_record_id();
                let res = data_init.init(
                    id,
                    ColorFeedbackData {
                        record_id,
                        surface: surface.clone(),
                    },
                );
                state.color_management.feedbacks.insert(
                    record_id,
                    ColorFeedbackRecord {
                        surface,
                        surface_id,
                        resource: res,
                        inert: false,
                        last_preferred_id: None,
                    },
                );
            }
            wp_color_manager_v1::Request::CreateIccCreator { obj } => {
                let _ = data_init.init(obj, ());
                resource.post_error(
                    ManagerError::UnsupportedFeature,
                    "ICC image descriptions are not supported",
                );
            }
            wp_color_manager_v1::Request::CreateParametricCreator { obj } => {
                let _ = data_init.init(obj, ImageDescCreatorData::new(resource.version()));
            }
            wp_color_manager_v1::Request::CreateWindowsScrgb { image_description } => {
                let desc = windows_scrgb_desc();
                let id = state.color_management.alloc_desc_id();
                let _ = init_ready_desc(image_description, data_init, id, desc, false);
            }
            wp_color_manager_v1::Request::CreateWindowsBt2100 { image_description } => {
                if resource.version() < 3 {
                    let _ = data_init.init(
                        image_description,
                        ImageDescData {
                            state: ImageDescState::Failed,
                        },
                    );
                    resource.post_error(
                        ManagerError::UnsupportedFeature,
                        "windows_bt2100 requires wp_color_manager_v1 v3",
                    );
                    return;
                }
                let desc = windows_bt2100_desc();
                let id = state.color_management.alloc_desc_id();
                let _ = init_ready_desc(image_description, data_init, id, desc, false);
            }
            wp_color_manager_v1::Request::GetImageDescription {
                image_description, ..
            } => {
                let _ = init_failed_desc(
                    image_description,
                    data_init,
                    ImageDescCause::Unsupported,
                    "external image description references are not supported".to_owned(),
                );
            }
            _ => {}
        }
    }
}

impl Dispatch<WpColorManagementOutputV1, ColorOutputData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpColorManagementOutputV1,
        request: wp_color_management_output_v1::Request,
        data: &ColorOutputData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_color_management_output_v1::Request::Destroy => {
                state.color_management.outputs.remove(&data.record_id);
            }
            wp_color_management_output_v1::Request::GetImageDescription { image_description } => {
                let live_output_id = state
                    .color_management
                    .outputs
                    .get(&data.record_id)
                    .filter(|rec| !rec.inert)
                    .and_then(|rec| {
                        let oid = rec.output_id?;
                        let upgraded = rec.weak_output.as_ref().and_then(WeakOutput::upgrade)?;
                        let managed = state.outputs.get(oid)?;
                        (managed.global.is_some()
                            && managed.is_independent()
                            && managed.wl_output == upgraded)
                            .then_some(oid)
                    });
                let Some(oid) = live_output_id else {
                    if let Some(rec) = state.color_management.outputs.get_mut(&data.record_id) {
                        rec.inert = true;
                    }
                    let _ = init_failed_desc(
                        image_description,
                        data_init,
                        ImageDescCause::NoOutput,
                        "output no longer exists".to_owned(),
                    );
                    return;
                };
                let desc = state.output_color_description(oid, resource.version(), None);
                let id = state.color_management.intern_desc_id(&desc);
                let _ = init_ready_desc(image_description, data_init, id, desc, true);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client_id: smithay::reexports::wayland_server::backend::ClientId,
        _resource: &WpColorManagementOutputV1,
        data: &ColorOutputData,
    ) {
        state.color_management.outputs.remove(&data.record_id);
    }
}

fn map_render_intent(raw: WEnum<RenderIntent>) -> Option<SurfaceColorRenderIntent> {
    match raw {
        WEnum::Value(RenderIntent::Perceptual) => Some(SurfaceColorRenderIntent::Perceptual),
        WEnum::Value(RenderIntent::Relative) => Some(SurfaceColorRenderIntent::Relative),
        WEnum::Value(RenderIntent::RelativeBpc) => Some(SurfaceColorRenderIntent::RelativeBpc),
        _ => None,
    }
}

fn set_surface_pending_desc(
    state: &mut KylverState,
    surface: &WlSurface,
    desc: Option<SurfaceColorDescription>,
) {
    let rev = state.color_management.next_surface_rev();
    with_states(surface, |states| {
        let mut guard = states
            .cached_state
            .get::<ColorManagementSurfaceCachedState>();
        let pending = guard.pending();
        pending.description = desc;
        pending.dirty_seq = rev;
    });
}

impl Dispatch<WpColorManagementSurfaceV1, ColorSurfaceData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpColorManagementSurfaceV1,
        request: wp_color_management_surface_v1::Request,
        data: &ColorSurfaceData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let is_inert = state
            .color_management
            .surfaces_by_wl
            .get(&data.surface_id)
            .is_some_and(|rec| rec.inert);
        match request {
            wp_color_management_surface_v1::Request::Destroy => {
                state
                    .color_management
                    .surfaces_by_wl
                    .remove(&data.surface_id);
                if !is_inert {
                    set_surface_pending_desc(state, &data.surface, None);
                }
            }
            wp_color_management_surface_v1::Request::SetImageDescription {
                image_description,
                render_intent,
            } => {
                if is_inert {
                    resource.post_error(
                        SurfaceError::Inert,
                        "wl_surface for wp_color_management_surface_v1 was destroyed",
                    );
                    return;
                }
                let Some(intent) = map_render_intent(render_intent) else {
                    resource.post_error(SurfaceError::RenderIntent, "unsupported rendering intent");
                    return;
                };
                let Some(img_data) = image_description.data::<ImageDescData>() else {
                    resource.post_error(
                        SurfaceError::ImageDescription,
                        "invalid image description object",
                    );
                    return;
                };
                let ImageDescState::Ready { desc, .. } = &img_data.state else {
                    resource.post_error(
                        SurfaceError::ImageDescription,
                        "image description is not ready",
                    );
                    return;
                };
                // Copy semantics: destroying `image_description` after this request has zero effect.
                let mut copied = *desc;
                copied.render_intent = intent;
                set_surface_pending_desc(state, &data.surface, Some(copied));
            }
            wp_color_management_surface_v1::Request::UnsetImageDescription => {
                if is_inert {
                    resource.post_error(
                        SurfaceError::Inert,
                        "wl_surface for wp_color_management_surface_v1 was destroyed",
                    );
                    return;
                }
                set_surface_pending_desc(state, &data.surface, None);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client_id: smithay::reexports::wayland_server::backend::ClientId,
        resource: &WpColorManagementSurfaceV1,
        data: &ColorSurfaceData,
    ) {
        let should_remove = state
            .color_management
            .surfaces_by_wl
            .get(&data.surface_id)
            .is_some_and(|rec| rec.resource == *resource);
        if should_remove {
            state
                .color_management
                .surfaces_by_wl
                .remove(&data.surface_id);
        }
    }
}

impl Dispatch<WpColorManagementSurfaceFeedbackV1, ColorFeedbackData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpColorManagementSurfaceFeedbackV1,
        request: wp_color_management_surface_feedback_v1::Request,
        data: &ColorFeedbackData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let is_inert = state
            .color_management
            .feedbacks
            .get(&data.record_id)
            .is_some_and(|rec| rec.inert);
        match request {
            wp_color_management_surface_feedback_v1::Request::Destroy => {
                state.color_management.feedbacks.remove(&data.record_id);
            }
            wp_color_management_surface_feedback_v1::Request::GetPreferred {
                image_description,
            }
            | wp_color_management_surface_feedback_v1::Request::GetPreferredParametric {
                image_description,
            } => {
                if is_inert {
                    let _ = data_init.init(
                        image_description,
                        ImageDescData {
                            state: ImageDescState::Failed,
                        },
                    );
                    resource.post_error(
                        FeedbackError::Inert,
                        "wl_surface for feedback object was destroyed",
                    );
                    return;
                }
                let desc =
                    state.preferred_description_for_surface(&data.surface, resource.version());
                let id = state.color_management.intern_desc_id(&desc);
                if let Some(rec) = state.color_management.feedbacks.get_mut(&data.record_id) {
                    rec.last_preferred_id = Some(id);
                }
                let _ = init_ready_desc(image_description, data_init, id, desc, true);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client_id: smithay::reexports::wayland_server::backend::ClientId,
        _resource: &WpColorManagementSurfaceFeedbackV1,
        data: &ColorFeedbackData,
    ) {
        state.color_management.feedbacks.remove(&data.record_id);
    }
}
