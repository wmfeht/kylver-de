// SPDX-License-Identifier: MIT

//! Server-only `frog_color_management_factory_v1` compatibility adapter feeding the shared
//! [`ColorManagementSurfaceCachedState`] on `wl_surface`.

use kylver_protocol::wayland::frog_color_management::{
    frog_color_managed_surface::{
        self, FrogColorManagedSurface, Primaries, RenderIntent, TransferFunction,
    },
    frog_color_management_factory_v1::{self, FrogColorManagementFactoryV1},
};
use smithay::{
    reexports::wayland_server::{
        Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, WEnum, backend::ObjectId,
        protocol::wl_surface::WlSurface,
    },
    wayland::compositor::with_states,
};

use crate::state::KylverState;

use super::{
    FrogSurfaceRecord,
    types::{
        ColorManagementSurfaceCachedState, SurfaceColorDescription, SurfaceColorRenderIntent,
        SurfacePrimaries, SurfaceTransferFunction, surface_object_id,
    },
};

/// User data attached to each `frog_color_managed_surface` resource.
#[derive(Clone, Debug)]
pub struct FrogSurfaceData {
    /// Backing `wl_surface` object ID.
    pub surface_id: ObjectId,
    /// Backing `wl_surface` handle.
    pub surface: WlSurface,
}

impl GlobalDispatch<FrogColorManagementFactoryV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<FrogColorManagementFactoryV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let _ = data_init.init(resource, ());
    }
}

impl Dispatch<FrogColorManagementFactoryV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &FrogColorManagementFactoryV1,
        request: frog_color_management_factory_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let frog_color_management_factory_v1::Request::GetColorManagedSurface {
            surface,
            callback,
        } = request
        {
            let surface_id = surface_object_id(&surface);
            let res = data_init.init(
                callback,
                FrogSurfaceData {
                    surface_id: surface_id.clone(),
                    surface: surface.clone(),
                },
            );
            let preferred = state.preferred_description_for_surface(&surface, 2);
            let packed = pack_frog_metadata(&preferred);
            emit_frog_metadata(&res, packed);
            state.color_management.frog_by_wl.insert(
                surface_id,
                FrogSurfaceRecord {
                    surface,
                    resource: res,
                    inert: false,
                    pending_transfer: None,
                    pending_primaries: None,
                    pending_min_lum: 0.2,
                    pending_max_lum: 80.0,
                    pending_target_primaries: None,
                    pending_max_cll: None,
                    pending_max_fall: None,
                    pending_render_intent: SurfaceColorRenderIntent::Perceptual,
                    last_metadata: Some(packed),
                },
            );
        }
    }
}

impl Dispatch<FrogColorManagedSurface, FrogSurfaceData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &FrogColorManagedSurface,
        request: frog_color_managed_surface::Request,
        data: &FrogSurfaceData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let mut clear_pending = false;
        let mut new_desc: Option<Option<SurfaceColorDescription>> = None;
        if let Some(rec) = state.color_management.frog_by_wl.get_mut(&data.surface_id) {
            if rec.inert {
                if matches!(request, frog_color_managed_surface::Request::Destroy) {
                    state.color_management.frog_by_wl.remove(&data.surface_id);
                }
                return;
            }
            (clear_pending, new_desc) = apply_frog_request(rec, request);
        }
        if clear_pending {
            state.color_management.frog_by_wl.remove(&data.surface_id);
            write_pending_desc(state, &data.surface, None);
        } else if let Some(desc_opt) = new_desc {
            write_pending_desc(state, &data.surface, desc_opt);
        }
    }

    fn destroyed(
        state: &mut Self,
        _client_id: smithay::reexports::wayland_server::backend::ClientId,
        resource: &FrogColorManagedSurface,
        data: &FrogSurfaceData,
    ) {
        let should_remove = state
            .color_management
            .frog_by_wl
            .get(&data.surface_id)
            .is_some_and(|rec| rec.resource == *resource);
        if should_remove {
            state.color_management.frog_by_wl.remove(&data.surface_id);
        }
    }
}

fn apply_frog_request(
    rec: &mut FrogSurfaceRecord,
    request: frog_color_managed_surface::Request,
) -> (bool, Option<Option<SurfaceColorDescription>>) {
    match request {
        frog_color_managed_surface::Request::Destroy => (true, None),
        frog_color_managed_surface::Request::SetKnownTransferFunction { transfer_function } => {
            rec.pending_transfer = map_frog_transfer(transfer_function);
            (false, Some(build_frog_desc(rec)))
        }
        frog_color_managed_surface::Request::SetKnownContainerColorVolume { primaries } => {
            rec.pending_primaries = map_frog_primaries(primaries);
            (false, Some(build_frog_desc(rec)))
        }
        frog_color_managed_surface::Request::SetRenderIntent { render_intent } => {
            rec.pending_render_intent = map_frog_render_intent(render_intent);
            (false, Some(build_frog_desc(rec)))
        }
        frog_color_managed_surface::Request::SetHdrMetadata {
            mastering_display_primary_red_x,
            mastering_display_primary_red_y,
            mastering_display_primary_green_x,
            mastering_display_primary_green_y,
            mastering_display_primary_blue_x,
            mastering_display_primary_blue_y,
            mastering_white_point_x,
            mastering_white_point_y,
            max_display_mastering_luminance,
            min_display_mastering_luminance,
            max_cll,
            max_fall,
        } => {
            if max_display_mastering_luminance > 0 {
                rec.pending_max_lum = max_display_mastering_luminance as f32;
            }
            rec.pending_min_lum = min_display_mastering_luminance as f32 / 10_000.0;
            if mastering_display_primary_red_x > 0 || mastering_display_primary_green_y > 0 {
                rec.pending_target_primaries = Some([
                    [
                        mastering_display_primary_red_x as f32 / 50_000.0,
                        mastering_display_primary_red_y as f32 / 50_000.0,
                    ],
                    [
                        mastering_display_primary_green_x as f32 / 50_000.0,
                        mastering_display_primary_green_y as f32 / 50_000.0,
                    ],
                    [
                        mastering_display_primary_blue_x as f32 / 50_000.0,
                        mastering_display_primary_blue_y as f32 / 50_000.0,
                    ],
                    [
                        mastering_white_point_x as f32 / 50_000.0,
                        mastering_white_point_y as f32 / 50_000.0,
                    ],
                ]);
            }
            rec.pending_max_cll = (max_cll > 0).then_some(max_cll);
            rec.pending_max_fall = (max_fall > 0).then_some(max_fall);
            (false, Some(build_frog_desc(rec)))
        }
        _ => (false, None),
    }
}

fn write_pending_desc(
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

fn map_frog_transfer(raw: WEnum<TransferFunction>) -> Option<SurfaceTransferFunction> {
    match raw {
        WEnum::Value(TransferFunction::Srgb) => Some(SurfaceTransferFunction::SrgbPiecewise),
        WEnum::Value(TransferFunction::Gamma22) => Some(SurfaceTransferFunction::Gamma22),
        WEnum::Value(TransferFunction::St2084Pq) => Some(SurfaceTransferFunction::St2084Pq),
        WEnum::Value(TransferFunction::ScrgbLinear) => Some(SurfaceTransferFunction::ExtLinear),
        _ => None,
    }
}

fn map_frog_primaries(raw: WEnum<Primaries>) -> Option<SurfacePrimaries> {
    match raw {
        WEnum::Value(Primaries::Rec709) => Some(SurfacePrimaries::Rec709),
        WEnum::Value(Primaries::Rec2020) => Some(SurfacePrimaries::Bt2020),
        _ => None,
    }
}

fn map_frog_render_intent(raw: WEnum<RenderIntent>) -> SurfaceColorRenderIntent {
    match raw {
        WEnum::Value(RenderIntent::Perceptual) => SurfaceColorRenderIntent::Perceptual,
        WEnum::Unknown(1) => SurfaceColorRenderIntent::Relative,
        WEnum::Unknown(2) => SurfaceColorRenderIntent::RelativeBpc,
        _ => SurfaceColorRenderIntent::Perceptual,
    }
}

fn build_frog_desc(rec: &FrogSurfaceRecord) -> Option<SurfaceColorDescription> {
    let transfer = rec.pending_transfer?;
    let primaries = rec.pending_primaries.unwrap_or(match transfer {
        SurfaceTransferFunction::St2084Pq => SurfacePrimaries::Bt2020,
        _ => SurfacePrimaries::Rec709,
    });
    let max_lum_nits = match transfer {
        SurfaceTransferFunction::St2084Pq => rec.pending_min_lum + 10_000.0,
        SurfaceTransferFunction::ExtLinear => 80.0,
        _ => rec.pending_max_lum.max(rec.pending_min_lum + 1.0),
    };
    let target_max_lum_nits = rec.pending_max_lum.max(rec.pending_min_lum + 1.0);
    Some(SurfaceColorDescription {
        transfer,
        primaries,
        min_lum_nits: rec.pending_min_lum,
        max_lum_nits,
        reference_lum_nits: if transfer.is_hdr() { 203.0 } else { 80.0 },
        target_primaries: rec
            .pending_target_primaries
            .unwrap_or_else(|| primaries.coordinates()),
        target_min_lum_nits: rec.pending_min_lum,
        target_max_lum_nits,
        max_cll_nits: rec.pending_max_cll,
        max_fall_nits: rec.pending_max_fall,
        render_intent: rec.pending_render_intent,
        is_windows_scrgb: transfer == SurfaceTransferFunction::ExtLinear,
        is_windows_bt2100: false,
        has_named_primaries: true,
    })
}

pub(super) fn pack_frog_metadata(desc: &SurfaceColorDescription) -> [u32; 12] {
    let p = desc.target_primaries;
    let xy = |v: f32| (f64::from(v) * 50_000.0).round().clamp(0.0, 50_000.0) as u32;
    [
        xy(p[0][0]),
        xy(p[0][1]),
        xy(p[1][0]),
        xy(p[1][1]),
        xy(p[2][0]),
        xy(p[2][1]),
        xy(p[3][0]),
        xy(p[3][1]),
        desc.target_max_lum_nits.round().clamp(0.0, 65_535.0) as u32,
        (f64::from(desc.target_min_lum_nits.max(0.0)) * 10_000.0)
            .round()
            .clamp(0.0, 65_535.0) as u32,
        desc.max_cll_nits.unwrap_or(0).min(65_535),
        desc.max_fall_nits.unwrap_or(0).min(65_535),
    ]
}

pub(super) fn emit_frog_metadata(resource: &FrogColorManagedSurface, m: [u32; 12]) {
    resource.preferred_metadata(
        m[0], m[1], m[2], m[3], m[4], m[5], m[6], m[7], m[8], m[9], m[10], m[11],
    );
}
