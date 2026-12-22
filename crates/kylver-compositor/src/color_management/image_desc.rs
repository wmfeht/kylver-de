// SPDX-License-Identifier: MIT

//! `wp_image_description_creator_params_v1`, `wp_image_description_creator_icc_v1`,
//! `wp_image_description_v1`, `wp_image_description_info_v1`, and
//! `wp_image_description_reference_v1` dispatch handlers.

use std::fs::File;
use std::io::Seek;
use std::os::unix::fs::FileExt;
use std::sync::{Arc, Mutex};

use kylver_core::hdr::icc::{
    CompiledIccProfile, IccTransform, MAX_ICC_BAD_SIZE_BYTES, MAX_ICC_SUPPORTED_BYTES,
    parse_icc_profile,
};
use kylver_core::hdr::identity_mat3;
use rustix::fs::{OFlags, fcntl_getfl};
use smithay::reexports::{
    wayland_protocols::wp::color_management::v1::server::{
        wp_color_manager_v1::{Primaries, TransferFunction},
        wp_image_description_creator_icc_v1::{
            self, Error as IccCreatorError, WpImageDescriptionCreatorIccV1,
        },
        wp_image_description_creator_params_v1::{
            self, Error as ParamsError, WpImageDescriptionCreatorParamsV1,
        },
        wp_image_description_info_v1::{self, WpImageDescriptionInfoV1},
        wp_image_description_reference_v1::{self, WpImageDescriptionReferenceV1},
        wp_image_description_v1::{
            self, Cause as ImageDescCause, Error as ImageDescError, WpImageDescriptionV1,
        },
    },
    wayland_server::{Client, DataInit, Dispatch, DisplayHandle, Resource, WEnum},
};

use crate::state::KylverState;

use super::types::{
    BT2020_PRIMARIES, ChromaticityCoords, IccSurfaceMeta, REC709_PRIMARIES,
    SurfaceColorDescription, SurfaceColorRenderIntent, SurfacePrimaries, SurfaceTransferFunction,
    desc_id_v1, nits_to_u32, nits_to_u32_10000, split_desc_id, xy_to_i32_million,
};

/// Lifecycle state stored inside each `wp_image_description_v1` object.
#[derive(Clone, Debug)]
pub enum ImageDescState {
    /// Not yet ready (no `ready`/`ready2` delivered yet).
    NotReady,
    /// Creation failed with `failed(cause, msg)`; only `destroy` is permitted.
    Failed,
    /// Ready immutable image description carrying its monotonic ID and info-permission flag.
    Ready {
        /// Monotonic non-zero 64-bit identity.
        id: u64,
        /// Full color description payload (copy semantics on destroy).
        desc: SurfaceColorDescription,
        /// Whether `get_information` is allowed (true only for output/preferred descriptions).
        allow_info: bool,
    },
}

/// User data attached to each `wp_image_description_v1`.
#[derive(Debug)]
pub struct ImageDescData {
    /// Current state of this description handle.
    pub state: ImageDescState,
}

/// Mutable builder state attached to each `wp_image_description_creator_params_v1`.
#[derive(Debug, Default)]
pub struct ParamsBuilder {
    version: u32,
    tf: Option<SurfaceTransferFunction>,
    primaries: Option<SurfacePrimaries>,
    luminances: Option<(u32, u32, u32)>,
    mastering_primaries: Option<ChromaticityCoords>,
    mastering_luminance: Option<(u32, u32)>,
    max_cll: Option<u32>,
    max_fall: Option<u32>,
}

/// User data attached to each `wp_image_description_creator_params_v1`.
#[derive(Debug)]
pub struct ImageDescCreatorData {
    builder: Mutex<ParamsBuilder>,
}

impl ImageDescCreatorData {
    /// Creates a new parametric image description builder scoped to bound protocol `version`.
    #[must_use]
    pub fn new(version: u32) -> Self {
        Self {
            builder: Mutex::new(ParamsBuilder {
                version,
                ..ParamsBuilder::default()
            }),
        }
    }
}

pub(super) fn emit_ready(resource: &WpImageDescriptionV1, id: u64) {
    if resource.version() >= 2 {
        let (hi, lo) = split_desc_id(id);
        resource.ready2(hi, lo);
    } else {
        resource.ready(desc_id_v1(id));
    }
}

pub(super) fn init_ready_desc(
    id_new: smithay::reexports::wayland_server::New<WpImageDescriptionV1>,
    data_init: &mut DataInit<'_, KylverState>,
    id: u64,
    desc: SurfaceColorDescription,
    allow_info: bool,
) -> WpImageDescriptionV1 {
    let res = data_init.init(
        id_new,
        ImageDescData {
            state: ImageDescState::Ready {
                id,
                desc,
                allow_info,
            },
        },
    );
    emit_ready(&res, id);
    res
}

pub(super) fn init_failed_desc(
    id_new: smithay::reexports::wayland_server::New<WpImageDescriptionV1>,
    data_init: &mut DataInit<'_, KylverState>,
    cause: ImageDescCause,
    msg: String,
) -> WpImageDescriptionV1 {
    let res = data_init.init(
        id_new,
        ImageDescData {
            state: ImageDescState::Failed,
        },
    );
    res.failed(cause, msg);
    res
}

fn map_named_tf(version: u32, raw: WEnum<TransferFunction>) -> Option<SurfaceTransferFunction> {
    let WEnum::Value(tf) = raw else {
        return None;
    };
    match tf {
        TransferFunction::Srgb if version == 1 => Some(SurfaceTransferFunction::SrgbPiecewise),
        TransferFunction::CompoundPower24 if version >= 2 => {
            Some(SurfaceTransferFunction::CompoundPower24)
        }
        TransferFunction::Bt1886 if version >= 2 => Some(SurfaceTransferFunction::Bt1886),
        TransferFunction::Gamma22 => Some(SurfaceTransferFunction::Gamma22),
        TransferFunction::ExtLinear => Some(SurfaceTransferFunction::ExtLinear),
        TransferFunction::St2084Pq => Some(SurfaceTransferFunction::St2084Pq),
        TransferFunction::Hlg => Some(SurfaceTransferFunction::Hlg),
        _ => None,
    }
}

fn map_named_primaries(raw: WEnum<Primaries>) -> Option<SurfacePrimaries> {
    let WEnum::Value(p) = raw else {
        return None;
    };
    match p {
        Primaries::Srgb => Some(SurfacePrimaries::Rec709),
        Primaries::Bt2020 => Some(SurfacePrimaries::Bt2020),
        Primaries::DisplayP3 => Some(SurfacePrimaries::DisplayP3),
        _ => None,
    }
}

fn default_luminances_for_tf(tf: SurfaceTransferFunction) -> (u32, u32, u32) {
    match tf {
        SurfaceTransferFunction::St2084Pq => (50, 10_000, 203),
        SurfaceTransferFunction::Hlg => (50, 1_000, 203),
        SurfaceTransferFunction::Bt1886 => (100, 100, 100),
        _ => (2_000, 80, 80),
    }
}

fn finalize_params(
    b: &ParamsBuilder,
) -> Result<SurfaceColorDescription, (ParamsError, &'static str)> {
    let (Some(tf), Some(primaries)) = (b.tf, b.primaries) else {
        return Err((
            ParamsError::IncompleteSet,
            "parametric image description requires both transfer function and primaries",
        ));
    };

    let (min_10000, raw_max, ref_nits) = b
        .luminances
        .unwrap_or_else(|| default_luminances_for_tf(tf));
    let min_lum_nits = min_10000 as f32 / 10_000.0;
    let ref_10000 = u64::from(ref_nits).saturating_mul(10_000);
    if ref_10000 <= u64::from(min_10000) {
        return Err((
            ParamsError::InvalidLuminance,
            "reference_lum must be greater than min_lum",
        ));
    }
    let max_lum_nits = if tf == SurfaceTransferFunction::St2084Pq {
        min_lum_nits + 10_000.0
    } else {
        let max_10000 = u64::from(raw_max).saturating_mul(10_000);
        if max_10000 <= u64::from(min_10000) {
            return Err((
                ParamsError::InvalidLuminance,
                "max_lum must be greater than min_lum",
            ));
        }
        raw_max as f32
    };

    let (m_min_10000, m_max) = b
        .mastering_luminance
        .unwrap_or((min_10000, max_lum_nits.round() as u32));
    if u64::from(m_max).saturating_mul(10_000) <= u64::from(m_min_10000) {
        return Err((
            ParamsError::InvalidLuminance,
            "mastering max luminance must be greater than min luminance",
        ));
    }

    if let (Some(cll), Some(fall)) = (b.max_cll, b.max_fall)
        && fall > cll
    {
        return Err((
            ParamsError::InvalidLuminance,
            "max_fall must be less than or equal to max_cll",
        ));
    }

    // Per color-management-v1.xml:1100-1106, mastering-range bounds on max_cll/max_fall are
    // enforced on v1 ONLY and relaxed on v2+.
    if b.version == 1 {
        validate_v1_light_levels(b, m_min_10000, m_max)?;
    }

    let target_primaries = b
        .mastering_primaries
        .unwrap_or_else(|| primaries.coordinates());
    Ok(SurfaceColorDescription {
        transfer: tf,
        primaries,
        min_lum_nits,
        max_lum_nits,
        reference_lum_nits: ref_nits as f32,
        target_primaries,
        target_min_lum_nits: m_min_10000 as f32 / 10_000.0,
        target_max_lum_nits: m_max as f32,
        max_cll_nits: b.max_cll,
        max_fall_nits: b.max_fall,
        render_intent: SurfaceColorRenderIntent::Perceptual,
        is_windows_scrgb: false,
        is_windows_bt2100: false,
        has_named_primaries: !matches!(primaries, SurfacePrimaries::Custom(_)),
        icc: None,
    })
}

fn validate_v1_light_levels(
    b: &ParamsBuilder,
    m_min_10000: u32,
    m_max: u32,
) -> Result<(), (ParamsError, &'static str)> {
    if let Some(cll) = b.max_cll {
        let cll_10000 = u64::from(cll).saturating_mul(10_000);
        if cll_10000 <= u64::from(m_min_10000) || cll > m_max {
            return Err((
                ParamsError::InvalidLuminance,
                "v1 max_cll must be strictly above mastering min and <= mastering max",
            ));
        }
    }
    if let Some(fall) = b.max_fall {
        let fall_10000 = u64::from(fall).saturating_mul(10_000);
        if fall_10000 <= u64::from(m_min_10000) || fall > m_max {
            return Err((
                ParamsError::InvalidLuminance,
                "v1 max_fall must be strictly above mastering min and <= mastering max",
            ));
        }
    }
    Ok(())
}

fn coords_from_million(raw: [[i32; 2]; 4]) -> ChromaticityCoords {
    raw.map(|[x, y]| [x as f32 / 1_000_000.0, y as f32 / 1_000_000.0])
}

impl Dispatch<WpImageDescriptionCreatorParamsV1, ImageDescCreatorData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpImageDescriptionCreatorParamsV1,
        request: wp_image_description_creator_params_v1::Request,
        data: &ImageDescCreatorData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let mut b = data
            .builder
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match request {
            wp_image_description_creator_params_v1::Request::SetTfNamed { tf } => {
                if b.tf.is_some() {
                    resource.post_error(ParamsError::AlreadySet, "transfer function already set");
                    return;
                }
                let Some(mapped) = map_named_tf(b.version, tf) else {
                    resource.post_error(
                        ParamsError::InvalidTf,
                        "unsupported named transfer function",
                    );
                    return;
                };
                b.tf = Some(mapped);
            }
            wp_image_description_creator_params_v1::Request::SetTfPower { eexp } => {
                if b.tf.is_some() {
                    resource.post_error(ParamsError::AlreadySet, "transfer function already set");
                    return;
                }
                if !(10_000..=100_000).contains(&eexp) {
                    resource.post_error(
                        ParamsError::InvalidTf,
                        "set_tf_power exponent must be in 1.0..=10.0",
                    );
                    return;
                }
                b.tf = Some(SurfaceTransferFunction::Power(eexp as f32 / 10_000.0));
            }
            wp_image_description_creator_params_v1::Request::SetPrimariesNamed { primaries } => {
                if b.primaries.is_some() {
                    resource.post_error(ParamsError::AlreadySet, "primaries already set");
                    return;
                }
                let Some(mapped) = map_named_primaries(primaries) else {
                    resource.post_error(
                        ParamsError::InvalidPrimariesNamed,
                        "unsupported named primaries",
                    );
                    return;
                };
                b.primaries = Some(mapped);
            }
            wp_image_description_creator_params_v1::Request::SetPrimaries {
                r_x,
                r_y,
                g_x,
                g_y,
                b_x,
                b_y,
                w_x,
                w_y,
            } => {
                if b.primaries.is_some() {
                    resource.post_error(ParamsError::AlreadySet, "primaries already set");
                    return;
                }
                b.primaries = Some(SurfacePrimaries::Custom(coords_from_million([
                    [r_x, r_y],
                    [g_x, g_y],
                    [b_x, b_y],
                    [w_x, w_y],
                ])));
            }
            wp_image_description_creator_params_v1::Request::SetLuminances {
                min_lum,
                max_lum,
                reference_lum,
            } => {
                if b.luminances.is_some() {
                    resource.post_error(ParamsError::AlreadySet, "luminances already set");
                    return;
                }
                if u64::from(reference_lum).saturating_mul(10_000) <= u64::from(min_lum) {
                    resource.post_error(
                        ParamsError::InvalidLuminance,
                        "reference_lum must be greater than min_lum",
                    );
                    return;
                }
                b.luminances = Some((min_lum, max_lum, reference_lum));
            }
            wp_image_description_creator_params_v1::Request::SetMasteringDisplayPrimaries {
                r_x,
                r_y,
                g_x,
                g_y,
                b_x,
                b_y,
                w_x,
                w_y,
            } => {
                if b.mastering_primaries.is_some() {
                    resource.post_error(
                        ParamsError::AlreadySet,
                        "mastering display primaries already set",
                    );
                    return;
                }
                b.mastering_primaries = Some(coords_from_million([
                    [r_x, r_y],
                    [g_x, g_y],
                    [b_x, b_y],
                    [w_x, w_y],
                ]));
            }
            wp_image_description_creator_params_v1::Request::SetMasteringLuminance {
                min_lum,
                max_lum,
            } => {
                if b.mastering_luminance.is_some() {
                    resource.post_error(ParamsError::AlreadySet, "mastering luminance already set");
                    return;
                }
                if u64::from(max_lum).saturating_mul(10_000) <= u64::from(min_lum) {
                    resource.post_error(
                        ParamsError::InvalidLuminance,
                        "mastering max_lum must be greater than min_lum",
                    );
                    return;
                }
                b.mastering_luminance = Some((min_lum, max_lum));
            }
            wp_image_description_creator_params_v1::Request::SetMaxCll { max_cll } => {
                b.max_cll = Some(max_cll);
            }
            wp_image_description_creator_params_v1::Request::SetMaxFall { max_fall } => {
                b.max_fall = Some(max_fall);
            }
            wp_image_description_creator_params_v1::Request::Create { image_description } => {
                match finalize_params(&b) {
                    Ok(desc) => {
                        let id = state.color_management.alloc_desc_id();
                        let _ = init_ready_desc(image_description, data_init, id, desc, false);
                    }
                    Err((err, msg)) => {
                        let _ = data_init.init(
                            image_description,
                            ImageDescData {
                                state: ImageDescState::Failed,
                            },
                        );
                        resource.post_error(err, msg);
                    }
                }
            }
            _ => {}
        }
    }
}

#[derive(Debug, Default)]
enum IccCreatorState {
    #[default]
    Empty,
    Loaded(Vec<u8>),
    Unsupported(String),
    ReadFailed(String),
    ProtocolErrored,
}

#[derive(Debug)]
pub struct IccCreatorData {
    state: Mutex<IccCreatorState>,
}

impl Default for IccCreatorData {
    fn default() -> Self {
        Self::new()
    }
}

impl IccCreatorData {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: Mutex::new(IccCreatorState::Empty),
        }
    }
}

fn validate_icc_fd(file: &mut File) -> Result<u64, &'static str> {
    let flags = fcntl_getfl(&*file).map_err(|_| "ICC fd flags could not be queried")?;
    if (flags & OFlags::ACCMODE) == OFlags::WRONLY {
        return Err("ICC fd must be readable");
    }
    file.stream_position()
        .map_err(|_| "ICC fd must be seekable")?;
    let meta = file
        .metadata()
        .map_err(|_| "ICC fd metadata could not be queried")?;
    Ok(meta.len())
}

fn ingest_icc_file(
    fd: std::os::fd::OwnedFd,
    offset: u32,
    length: u32,
) -> Result<IccCreatorState, (IccCreatorError, &'static str)> {
    let mut file = File::from(fd);
    let file_size = validate_icc_fd(&mut file).map_err(|msg| (IccCreatorError::BadFd, msg))?;
    let len_usize = length as usize;
    if length == 0 || len_usize > MAX_ICC_BAD_SIZE_BYTES {
        return Err((
            IccCreatorError::BadSize,
            "ICC profile length must be in 1..=33554432 bytes",
        ));
    }
    let end = u64::from(offset).checked_add(u64::from(length));
    if end.is_none_or(|e| e > file_size) {
        return Err((
            IccCreatorError::OutOfFile,
            "ICC offset + length exceeds file size",
        ));
    }
    if len_usize > MAX_ICC_SUPPORTED_BYTES {
        return Ok(IccCreatorState::Unsupported(
            "ICC profile exceeds 4 MiB limit".to_owned(),
        ));
    }
    let mut buf = vec![0_u8; len_usize];
    match file.read_exact_at(&mut buf, u64::from(offset)) {
        Ok(()) => Ok(IccCreatorState::Loaded(buf)),
        Err(err) => Ok(IccCreatorState::ReadFailed(format!(
            "failed to read ICC profile: {err}"
        ))),
    }
}

fn icc_surface_desc(compiled: &CompiledIccProfile) -> SurfaceColorDescription {
    let (is_lut3d, rgb_to_bt2020) = match compiled.transform() {
        IccTransform::MatrixTrc(mt) => (false, mt.rgb_to_bt2020()),
        IccTransform::Lut3d(_) => (true, identity_mat3()),
    };
    SurfaceColorDescription {
        icc: Some(IccSurfaceMeta {
            digest: compiled.digest(),
            is_lut3d,
            rgb_to_bt2020,
        }),
        has_named_primaries: false,
        ..SurfaceColorDescription::default_sdr(false)
    }
}

struct IccCreateTarget<'a, 'b> {
    resource: &'a WpImageDescriptionCreatorIccV1,
    image_description: smithay::reexports::wayland_server::New<WpImageDescriptionV1>,
    data_init: &'a mut DataInit<'b, KylverState>,
}

fn handle_icc_create(
    state: &mut KylverState,
    creator_state: IccCreatorState,
    target: IccCreateTarget<'_, '_>,
) {
    let IccCreateTarget {
        resource,
        image_description,
        data_init,
    } = target;
    match creator_state {
        IccCreatorState::Empty => {
            let _ = data_init.init(
                image_description,
                ImageDescData {
                    state: ImageDescState::Failed,
                },
            );
            resource.post_error(
                IccCreatorError::IncompleteSet,
                "ICC file must be set before create",
            );
        }
        IccCreatorState::ProtocolErrored => {
            let _ = data_init.init(
                image_description,
                ImageDescData {
                    state: ImageDescState::Failed,
                },
            );
        }
        IccCreatorState::Unsupported(msg) => {
            let _ = init_failed_desc(
                image_description,
                data_init,
                ImageDescCause::Unsupported,
                msg,
            );
        }
        IccCreatorState::ReadFailed(msg) => {
            let _ = init_failed_desc(
                image_description,
                data_init,
                ImageDescCause::OperatingSystem,
                msg,
            );
        }
        IccCreatorState::Loaded(bytes) => match parse_icc_profile(&bytes) {
            Ok(compiled) => {
                let desc = icc_surface_desc(&compiled);
                state.color_management.store_icc_profile(Arc::new(compiled));
                let id = state.color_management.alloc_desc_id();
                // Client-created ICC descriptions never permit get_information.
                let _ = init_ready_desc(image_description, data_init, id, desc, false);
            }
            Err(err) => {
                let _ = init_failed_desc(
                    image_description,
                    data_init,
                    ImageDescCause::Unsupported,
                    err.to_string(),
                );
            }
        },
    }
}

impl Dispatch<WpImageDescriptionCreatorIccV1, IccCreatorData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpImageDescriptionCreatorIccV1,
        request: wp_image_description_creator_icc_v1::Request,
        data: &IccCreatorData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let mut guard = data
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match request {
            wp_image_description_creator_icc_v1::Request::SetIccFile {
                icc_profile,
                offset,
                length,
            } => {
                if !matches!(*guard, IccCreatorState::Empty) {
                    resource.post_error(IccCreatorError::AlreadySet, "ICC file already set");
                    return;
                }
                match ingest_icc_file(icc_profile, offset, length) {
                    Ok(next) => *guard = next,
                    Err((err, msg)) => {
                        *guard = IccCreatorState::ProtocolErrored;
                        resource.post_error(err, msg);
                    }
                }
            }
            wp_image_description_creator_icc_v1::Request::Create { image_description } => {
                let taken = std::mem::replace(&mut *guard, IccCreatorState::Empty);
                drop(guard);
                handle_icc_create(
                    state,
                    taken,
                    IccCreateTarget {
                        resource,
                        image_description,
                        data_init,
                    },
                );
            }
            _ => {}
        }
    }
}

impl Dispatch<WpImageDescriptionV1, ImageDescData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WpImageDescriptionV1,
        request: wp_image_description_v1::Request,
        data: &ImageDescData,
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wp_image_description_v1::Request::Destroy => {}
            wp_image_description_v1::Request::GetInformation { information } => {
                let info_res = data_init.init(information, ());
                // Per protocol spec, check `not_ready` strictly BEFORE `no_information`.
                let ImageDescState::Ready {
                    desc, allow_info, ..
                } = &data.state
                else {
                    resource.post_error(ImageDescError::NotReady, "image description is not ready");
                    return;
                };
                if !*allow_info {
                    resource.post_error(
                        ImageDescError::NoInformation,
                        "client-created image descriptions do not allow get_information",
                    );
                    return;
                }
                send_description_info(&info_res, desc);
                state.color_management.pending_info_done.push(info_res);
            }
            _ => {}
        }
    }
}

impl Dispatch<WpImageDescriptionInfoV1, ()> for KylverState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WpImageDescriptionInfoV1,
        _request: wp_image_description_info_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<WpImageDescriptionReferenceV1, ()> for KylverState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WpImageDescriptionReferenceV1,
        _request: wp_image_description_reference_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

fn send_description_info(info: &WpImageDescriptionInfoV1, desc: &SurfaceColorDescription) {
    let p = desc.primaries.coordinates();
    info.primaries(
        xy_to_i32_million(p[0][0]),
        xy_to_i32_million(p[0][1]),
        xy_to_i32_million(p[1][0]),
        xy_to_i32_million(p[1][1]),
        xy_to_i32_million(p[2][0]),
        xy_to_i32_million(p[2][1]),
        xy_to_i32_million(p[3][0]),
        xy_to_i32_million(p[3][1]),
    );
    if desc.has_named_primaries {
        let named = match desc.primaries {
            SurfacePrimaries::Rec709 => Some(Primaries::Srgb),
            SurfacePrimaries::Bt2020 => Some(Primaries::Bt2020),
            SurfacePrimaries::DisplayP3 => Some(Primaries::DisplayP3),
            SurfacePrimaries::Custom(_) => None,
        };
        if let Some(named_p) = named {
            info.primaries_named(named_p);
        }
    }
    match desc.transfer {
        SurfaceTransferFunction::Power(exp) => {
            info.tf_power((f64::from(exp) * 10_000.0).round() as u32);
        }
        tf => {
            let named = match tf {
                SurfaceTransferFunction::SrgbPiecewise => TransferFunction::Srgb,
                SurfaceTransferFunction::CompoundPower24 => TransferFunction::CompoundPower24,
                SurfaceTransferFunction::Gamma22 => TransferFunction::Gamma22,
                SurfaceTransferFunction::Bt1886 => TransferFunction::Bt1886,
                SurfaceTransferFunction::ExtLinear => TransferFunction::ExtLinear,
                SurfaceTransferFunction::St2084Pq => TransferFunction::St2084Pq,
                SurfaceTransferFunction::Hlg => TransferFunction::Hlg,
                SurfaceTransferFunction::Power(_) => unreachable!(),
            };
            info.tf_named(named);
        }
    }
    info.luminances(
        nits_to_u32_10000(desc.min_lum_nits),
        nits_to_u32(desc.max_lum_nits),
        nits_to_u32(desc.reference_lum_nits),
    );
    let tp = desc.target_primaries;
    info.target_primaries(
        xy_to_i32_million(tp[0][0]),
        xy_to_i32_million(tp[0][1]),
        xy_to_i32_million(tp[1][0]),
        xy_to_i32_million(tp[1][1]),
        xy_to_i32_million(tp[2][0]),
        xy_to_i32_million(tp[2][1]),
        xy_to_i32_million(tp[3][0]),
        xy_to_i32_million(tp[3][1]),
    );
    info.target_luminance(
        nits_to_u32_10000(desc.target_min_lum_nits),
        nits_to_u32(desc.target_max_lum_nits),
    );
    if let Some(cll) = desc.max_cll_nits {
        info.target_max_cll(cll);
    }
    if let Some(fall) = desc.max_fall_nits {
        info.target_max_fall(fall);
    }
}

/// Ensures Windows-scRGB default description matches `color-management-v1.xml:481-505`.
pub(super) const fn windows_scrgb_desc() -> SurfaceColorDescription {
    SurfaceColorDescription {
        transfer: SurfaceTransferFunction::ExtLinear,
        primaries: SurfacePrimaries::Rec709,
        min_lum_nits: 0.0,
        max_lum_nits: 80.0,
        reference_lum_nits: 203.0,
        target_primaries: REC709_PRIMARIES,
        target_min_lum_nits: 0.0,
        target_max_lum_nits: 10_000.0,
        max_cll_nits: None,
        max_fall_nits: None,
        render_intent: SurfaceColorRenderIntent::Perceptual,
        is_windows_scrgb: true,
        is_windows_bt2100: false,
        has_named_primaries: true,
        icc: None,
    }
}

/// Ensures Windows-BT.2100 default description matches `color-management-v1.xml:608-619`.
pub(super) const fn windows_bt2100_desc() -> SurfaceColorDescription {
    SurfaceColorDescription {
        transfer: SurfaceTransferFunction::St2084Pq,
        primaries: SurfacePrimaries::Bt2020,
        min_lum_nits: 0.005,
        max_lum_nits: 10_000.005,
        reference_lum_nits: 203.0,
        target_primaries: BT2020_PRIMARIES,
        target_min_lum_nits: 0.005,
        target_max_lum_nits: 10_000.0,
        max_cll_nits: None,
        max_fall_nits: None,
        render_intent: SurfaceColorRenderIntent::Perceptual,
        is_windows_scrgb: false,
        is_windows_bt2100: true,
        has_named_primaries: true,
        icc: None,
    }
}
