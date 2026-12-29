// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::sync::Arc;

use moxcms::{
    Chromaticity, ColorPrimaries, ColorProfile, DataColorSpace, Layout, ProfileText,
    RenderingIntent, ToneReprCurve, TransformOptions, XyY,
};
use sha2::{Digest, Sha256};

use super::color::{
    BT2020_PRIMARIES, D65_WHITE, Mat3, REC709_PRIMARIES, bradford_adapt_xyz_matrix, invert_mat3,
    mul_mat3, mul_mat3_vec3, pq_to_linear, xy_to_xyz,
};
use super::icc::{
    ICC_D50_WHITE_XYZ, ICC_LUT_3D_SIZE, ICC_TRC_TABLE_LEN, IccParseError, IccProfileClass,
    IccVersion, d50_to_bt2020_matrix, extract_trc_table, matrix3d_to_mat3, sample_trc_1d,
    validate_icc_size, validate_icc_version, validate_profile_header,
};
use super::icc_vcgt::{VcgtCurves, parse_vcgt_tag};
use super::lut::{CubeLut, CubeLutParts, MAX_LUT_3D_SIZE, MIN_LUT_3D_SIZE};

const SDR_SHAPER_GAMMA: f32 = 2.2;
const SDR_SHAPER_LEN: usize = 1024;
const MAX_OUTPUT_ICC_CACHE_ENTRIES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OutputIccPolarity {
    Sdr,
    Hdr,
}

impl OutputIccPolarity {
    #[must_use]
    pub const fn from_hdr_enabled(hdr_enabled: bool) -> Self {
        if hdr_enabled { Self::Hdr } else { Self::Sdr }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sdr => "sdr",
            Self::Hdr => "hdr",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OutputIccCacheKey {
    pub sha256: [u8; 32],
    pub polarity: OutputIccPolarity,
    pub lut_size: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IccProfileMetadata {
    pub digest: [u8; 32],
    pub version: IccVersion,
    pub profile_class: IccProfileClass,
    pub description: Option<String>,
    pub primaries_xy: Option<[[f32; 2]; 4]>,
    pub white_point_xy: Option<[f32; 2]>,
    pub vcgt_present: bool,
    pub has_b2a: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompiledOutputIccProfile {
    pub metadata: IccProfileMetadata,
    pub lut: Arc<CubeLut>,
    pub polarity: OutputIccPolarity,
    pub output_is_encoded: bool,
    pub used_b2a: bool,
}

#[derive(Debug, Default)]
pub struct OutputIccLutCache {
    next_tick: u64,
    entries: HashMap<OutputIccCacheKey, (CompiledOutputIccProfile, u64)>,
}

impl OutputIccLutCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&mut self, key: &OutputIccCacheKey) -> Option<CompiledOutputIccProfile> {
        let entry = self.entries.get_mut(key)?;
        self.next_tick = self.next_tick.wrapping_add(1).max(1);
        entry.1 = self.next_tick;
        Some(entry.0.clone())
    }

    pub fn insert(&mut self, key: OutputIccCacheKey, compiled: CompiledOutputIccProfile) {
        self.next_tick = self.next_tick.wrapping_add(1).max(1);
        self.evict_if_full(&key);
        self.entries.insert(key, (compiled, self.next_tick));
    }

    fn evict_if_full(&mut self, incoming: &OutputIccCacheKey) {
        if self.entries.len() < MAX_OUTPUT_ICC_CACHE_ENTRIES || self.entries.contains_key(incoming)
        {
            return;
        }
        if let Some(victim) = self
            .entries
            .iter()
            .min_by_key(|(_, (_, tick))| *tick)
            .map(|(k, _)| *k)
        {
            self.entries.remove(&victim);
        }
    }

    pub fn get_or_compile(
        &mut self,
        bytes: &[u8],
        polarity: OutputIccPolarity,
        lut_size: usize,
    ) -> Result<(CompiledOutputIccProfile, bool), IccParseError> {
        validate_icc_size(bytes.len())?;
        let digest: [u8; 32] = Sha256::digest(bytes).into();
        let key = OutputIccCacheKey {
            sha256: digest,
            polarity,
            lut_size,
        };
        if let Some(hit) = self.get(&key) {
            return Ok((hit, true));
        }
        let compiled = compile_output_icc_profile(bytes, polarity, lut_size)?;
        self.insert(key, compiled.clone());
        Ok((compiled, false))
    }
}

pub fn parse_icc_metadata(bytes: &[u8]) -> Result<IccProfileMetadata, IccParseError> {
    validate_icc_size(bytes.len())?;
    let profile = ColorProfile::new_from_slice(bytes).map_err(|err| IccParseError::Malformed {
        detail: err.to_string(),
    })?;
    let version = validate_icc_version(bytes)?;
    let profile_class = validate_profile_header(&profile)?;
    let vcgt = parse_vcgt_tag(bytes)?;
    let digest = Sha256::digest(bytes).into();
    Ok(extract_metadata(
        &profile,
        IccHeaderFacts {
            digest,
            version,
            profile_class,
            vcgt_present: vcgt.is_some(),
        },
    ))
}

pub fn compile_output_icc_profile(
    bytes: &[u8],
    polarity: OutputIccPolarity,
    lut_size: usize,
) -> Result<CompiledOutputIccProfile, IccParseError> {
    let mut noop = |_: &'static str, _: f32| {};
    compile_output_icc_with_progress(bytes, polarity, lut_size, &mut noop)
}

pub fn compile_output_icc_with_progress(
    bytes: &[u8],
    polarity: OutputIccPolarity,
    lut_size: usize,
    on_progress: &mut dyn FnMut(&'static str, f32),
) -> Result<CompiledOutputIccProfile, IccParseError> {
    if !(MIN_LUT_3D_SIZE..=MAX_LUT_3D_SIZE).contains(&lut_size) {
        return Err(IccParseError::Unsupported {
            reason: "output ICC LUT size must be between 17 and 65",
        });
    }
    on_progress("Validating ICC profile", 0.05);
    validate_icc_size(bytes.len())?;
    let profile = ColorProfile::new_from_slice(bytes).map_err(|err| IccParseError::Malformed {
        detail: err.to_string(),
    })?;
    let version = validate_icc_version(bytes)?;
    let profile_class = validate_profile_header(&profile)?;
    let vcgt = parse_vcgt_tag(bytes)?;
    let digest = Sha256::digest(bytes).into();
    let metadata = extract_metadata(
        &profile,
        IccHeaderFacts {
            digest,
            version,
            profile_class,
            vcgt_present: vcgt.is_some(),
        },
    );

    on_progress("Building 3D color LUT", 0.15);
    let (data_3d, used_b2a) = build_output_grid(&profile, polarity, lut_size, on_progress)?;

    on_progress("Applying calibration curves", 0.90);
    let finalized = apply_vcgt_and_validate(data_3d, vcgt.as_ref())?;
    let lut = CubeLut::from_parts(CubeLutParts {
        title: metadata.description.clone(),
        domain_min: [0.0, 0.0, 0.0],
        domain_max: [1.0, 1.0, 1.0],
        shaper_1d: build_shaper_for_polarity(polarity),
        lut_3d_size: lut_size,
        data_3d: finalized,
    })
    .map_err(|err| IccParseError::Malformed {
        detail: err.to_string(),
    })?;
    on_progress("Ready", 1.0);

    Ok(CompiledOutputIccProfile {
        metadata,
        lut: Arc::new(lut),
        polarity,
        output_is_encoded: true,
        used_b2a,
    })
}

fn build_output_grid(
    profile: &ColorProfile,
    polarity: OutputIccPolarity,
    lut_size: usize,
    on_progress: &mut dyn FnMut(&'static str, f32),
) -> Result<(Vec<[f32; 3]>, bool), IccParseError> {
    if let Some(intent) = select_b2a_intent(profile) {
        let grid = compile_b2a_output_grid(
            profile,
            B2aGridSpec {
                intent,
                polarity,
                lut_size,
            },
            on_progress,
        )?;
        Ok((grid, true))
    } else if profile.pcs == DataColorSpace::Xyz && profile.is_matrix_shaper() {
        let grid = compile_matrix_trc_output_grid(profile, polarity, lut_size, on_progress)?;
        Ok((grid, false))
    } else {
        Err(IccParseError::Unsupported {
            reason: "profile lacks supported B2A LUT or matrix+TRC tags",
        })
    }
}

pub fn synthesize_edid_icc_v4(
    description: &str,
    primaries_xy: Option<[[f32; 2]; 4]>,
    hdr_pq: bool,
) -> Result<Vec<u8>, IccParseError> {
    let mut profile = if hdr_pq {
        ColorProfile::new_bt2020_pq()
    } else {
        ColorProfile::new_srgb()
    };
    let coords = primaries_xy
        .filter(|prim| {
            prim.iter()
                .flatten()
                .all(|v| v.is_finite() && *v > 0.0 && *v < 1.0)
        })
        .unwrap_or_else(|| {
            let p = if hdr_pq {
                BT2020_PRIMARIES
            } else {
                REC709_PRIMARIES
            };
            [
                [p.red.x, p.red.y],
                [p.green.x, p.green.y],
                [p.blue.x, p.blue.y],
                [D65_WHITE.x, D65_WHITE.y],
            ]
        });
    let wp = XyY::new(f64::from(coords[3][0]), f64::from(coords[3][1]), 1.0);
    let cp = ColorPrimaries {
        red: Chromaticity::new(coords[0][0], coords[0][1]),
        green: Chromaticity::new(coords[1][0], coords[1][1]),
        blue: Chromaticity::new(coords[2][0], coords[2][1]),
    };
    profile.update_rgb_colorimetry(wp, cp);
    let clean_desc = description.trim();
    if !clean_desc.is_empty() {
        profile.description = Some(ProfileText::PlainString(clean_desc.to_owned()));
    }
    let bytes = profile.encode().map_err(|err| IccParseError::Malformed {
        detail: err.to_string(),
    })?;
    let _ = parse_icc_metadata(&bytes)?;
    Ok(bytes)
}

pub fn default_output_icc_lut_size() -> usize {
    ICC_LUT_3D_SIZE
}

struct IccHeaderFacts {
    digest: [u8; 32],
    version: IccVersion,
    profile_class: IccProfileClass,
    vcgt_present: bool,
}

fn extract_metadata(profile: &ColorProfile, facts: IccHeaderFacts) -> IccProfileMetadata {
    let description = extract_profile_description(profile);
    let primaries_xy = extract_display_primaries(profile);
    let white_point_xy = primaries_xy
        .map(|p| p[3])
        .or_else(|| extract_media_white_xy(profile));
    IccProfileMetadata {
        digest: facts.digest,
        version: facts.version,
        profile_class: facts.profile_class,
        description,
        primaries_xy,
        white_point_xy,
        vcgt_present: facts.vcgt_present,
        has_b2a: select_b2a_intent(profile).is_some(),
    }
}

fn extract_profile_description(profile: &ColorProfile) -> Option<String> {
    let raw = match profile.description.as_ref()? {
        ProfileText::PlainString(s) => s.as_str(),
        ProfileText::Localizable(list) => list.first().map(|s| s.value.as_str())?,
        ProfileText::Description(d) => {
            if !d.ascii_string.trim().is_empty() {
                d.ascii_string.as_str()
            } else if !d.unicode_string.trim().is_empty() {
                d.unicode_string.as_str()
            } else {
                d.mac_string.as_str()
            }
        }
    };
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn extract_display_primaries(profile: &ColorProfile) -> Option<[[f32; 2]; 4]> {
    let rgb_to_xyz_d50 = matrix3d_to_mat3(profile.colorant_matrix()).ok()?;
    let d50_to_d65 = bradford_adapt_xyz_matrix(ICC_D50_WHITE_XYZ, xy_to_xyz(D65_WHITE));
    let rgb_to_xyz_d65 = mul_mat3(d50_to_d65, rgb_to_xyz_d50);
    let red = xyz_to_xy([
        rgb_to_xyz_d65[0][0],
        rgb_to_xyz_d65[1][0],
        rgb_to_xyz_d65[2][0],
    ])?;
    let green = xyz_to_xy([
        rgb_to_xyz_d65[0][1],
        rgb_to_xyz_d65[1][1],
        rgb_to_xyz_d65[2][1],
    ])?;
    let blue = xyz_to_xy([
        rgb_to_xyz_d65[0][2],
        rgb_to_xyz_d65[1][2],
        rgb_to_xyz_d65[2][2],
    ])?;
    let white = extract_media_white_xy(profile).unwrap_or([D65_WHITE.x, D65_WHITE.y]);
    Some([red, green, blue, white])
}

fn extract_media_white_xy(profile: &ColorProfile) -> Option<[f32; 2]> {
    let wp = profile.media_white_point?;
    xyz_to_xy([wp.x as f32, wp.y as f32, wp.z as f32])
}

fn is_unit_chromaticity(v: f32) -> bool {
    v.is_finite() && (0.0..=1.0).contains(&v)
}

fn xyz_to_xy(xyz: [f32; 3]) -> Option<[f32; 2]> {
    let sum = xyz[0] + xyz[1] + xyz[2];
    if !sum.is_finite() || sum <= 1e-6 {
        return None;
    }
    let x = xyz[0] / sum;
    let y = xyz[1] / sum;
    (is_unit_chromaticity(x) && is_unit_chromaticity(y)).then_some([x, y])
}

fn select_b2a_intent(profile: &ColorProfile) -> Option<RenderingIntent> {
    let preferred = match profile.rendering_intent {
        RenderingIntent::AbsoluteColorimetric => RenderingIntent::RelativeColorimetric,
        other => other,
    };
    let candidates = [
        (preferred, has_b2a_for_intent(profile, preferred)),
        (
            RenderingIntent::RelativeColorimetric,
            profile.lut_b_to_a_colorimetric.is_some(),
        ),
        (
            RenderingIntent::Perceptual,
            profile.lut_b_to_a_perceptual.is_some(),
        ),
        (
            RenderingIntent::Saturation,
            profile.lut_b_to_a_saturation.is_some(),
        ),
    ];
    candidates.into_iter().find(|(_, ok)| *ok).map(|(i, _)| i)
}

fn has_b2a_for_intent(profile: &ColorProfile, intent: RenderingIntent) -> bool {
    match intent {
        RenderingIntent::AbsoluteColorimetric | RenderingIntent::RelativeColorimetric => {
            profile.lut_b_to_a_colorimetric.is_some()
        }
        RenderingIntent::Perceptual => profile.lut_b_to_a_perceptual.is_some(),
        RenderingIntent::Saturation => profile.lut_b_to_a_saturation.is_some(),
    }
}

fn linear_bt2020_working_profile() -> ColorProfile {
    let mut profile = ColorProfile::new_bt2020();
    let linear = ToneReprCurve::Parametric(vec![1.0]);
    profile.red_trc = Some(linear.clone());
    profile.green_trc = Some(linear.clone());
    profile.blue_trc = Some(linear);
    profile.cicp = None;
    profile
}

fn grid_input_to_linear_bt2020(u1: [f32; 3], polarity: OutputIccPolarity) -> [f32; 3] {
    match polarity {
        OutputIccPolarity::Sdr => u1.map(|v| v.clamp(0.0, 1.0).powf(SDR_SHAPER_GAMMA)),
        OutputIccPolarity::Hdr => u1.map(|v| pq_to_linear(v.clamp(0.0, 1.0))),
    }
}

struct B2aGridSpec {
    intent: RenderingIntent,
    polarity: OutputIccPolarity,
    lut_size: usize,
}

fn compile_b2a_output_grid(
    profile: &ColorProfile,
    spec: B2aGridSpec,
    on_progress: &mut dyn FnMut(&'static str, f32),
) -> Result<Vec<[f32; 3]>, IccParseError> {
    let B2aGridSpec {
        intent,
        polarity,
        lut_size,
    } = spec;
    let src = linear_bt2020_working_profile();
    let options = TransformOptions {
        rendering_intent: intent,
        allow_use_cicp_transfer: false,
        prefer_fixed_point: false,
        ..TransformOptions::default()
    };
    let executor = src
        .create_transform_f32(Layout::Rgb, profile, Layout::Rgb, options)
        .map_err(|err| IccParseError::Malformed {
            detail: err.to_string(),
        })?;

    let slice_len = lut_size * lut_size * 3;
    let mut slice_in = vec![0.0_f32; slice_len];
    let mut slice_out = vec![0.0_f32; slice_len];
    let mut out = Vec::with_capacity(lut_size * lut_size * lut_size);
    let denom = (lut_size - 1) as f32;

    for b in 0..lut_size {
        let bf = b as f32 / denom;
        let mut idx = 0;
        for g in 0..lut_size {
            let gf = g as f32 / denom;
            for r in 0..lut_size {
                let rf = r as f32 / denom;
                let lin = grid_input_to_linear_bt2020([rf, gf, bf], polarity);
                slice_in[idx] = lin[0];
                slice_in[idx + 1] = lin[1];
                slice_in[idx + 2] = lin[2];
                idx += 3;
            }
        }
        executor
            .transform(&slice_in, &mut slice_out)
            .map_err(|err| IccParseError::Malformed {
                detail: err.to_string(),
            })?;
        let (triplets, _) = slice_out.as_chunks::<3>();
        for &rgb in triplets {
            out.push(rgb);
        }
        let frac = 0.15 + 0.72 * ((b + 1) as f32 / lut_size as f32);
        on_progress("Building 3D color LUT", frac);
    }
    Ok(out)
}

fn compile_matrix_trc_output_grid(
    profile: &ColorProfile,
    polarity: OutputIccPolarity,
    lut_size: usize,
    on_progress: &mut dyn FnMut(&'static str, f32),
) -> Result<Vec<[f32; 3]>, IccParseError> {
    let rgb_to_xyz_d50 = matrix3d_to_mat3(profile.colorant_matrix())?;
    let bt2020_to_d50 =
        invert_mat3(d50_to_bt2020_matrix()?).ok_or_else(|| IccParseError::Malformed {
            detail: "D50-to-BT.2020 matrix is singular".to_string(),
        })?;
    let xyz_d50_to_rgb = invert_mat3(rgb_to_xyz_d50).ok_or_else(|| IccParseError::Malformed {
        detail: "colorant matrix is singular".to_string(),
    })?;
    let bt2020_to_rgb: Mat3 = mul_mat3(xyz_d50_to_rgb, bt2020_to_d50);
    if !bt2020_to_rgb.iter().flatten().all(|v| v.is_finite()) {
        return Err(IccParseError::NonFiniteValue {
            stage: "inverse colorant matrix",
        });
    }
    let (Some(red), Some(green), Some(blue)) =
        (&profile.red_trc, &profile.green_trc, &profile.blue_trc)
    else {
        return Err(IccParseError::Unsupported {
            reason: "missing RGB TRC tags",
        });
    };
    let inv_trcs = [
        invert_trc_table(&extract_trc_table(red)?),
        invert_trc_table(&extract_trc_table(green)?),
        invert_trc_table(&extract_trc_table(blue)?),
    ];

    let mut out = Vec::with_capacity(lut_size * lut_size * lut_size);
    let denom = (lut_size - 1) as f32;
    for b in 0..lut_size {
        let bf = b as f32 / denom;
        for g in 0..lut_size {
            let gf = g as f32 / denom;
            for r in 0..lut_size {
                let rf = r as f32 / denom;
                let lin_bt2020 = grid_input_to_linear_bt2020([rf, gf, bf], polarity);
                let lin_dst = mul_mat3_vec3(bt2020_to_rgb, lin_bt2020);
                let enc = [
                    sample_trc_1d(&inv_trcs[0], lin_dst[0]),
                    sample_trc_1d(&inv_trcs[1], lin_dst[1]),
                    sample_trc_1d(&inv_trcs[2], lin_dst[2]),
                ];
                out.push(enc);
            }
        }
        let frac = 0.15 + 0.72 * ((b + 1) as f32 / lut_size as f32);
        on_progress("Building 3D color LUT", frac);
    }
    Ok(out)
}

fn invert_trc_table(forward: &[f32; ICC_TRC_TABLE_LEN]) -> [f32; ICC_TRC_TABLE_LEN] {
    let mut inv = [0.0_f32; ICC_TRC_TABLE_LEN];
    let max_idx = (ICC_TRC_TABLE_LEN - 1) as f32;
    let mut cursor = 0usize;
    for (i, slot) in inv.iter_mut().enumerate() {
        let target = i as f32 / max_idx;
        while cursor + 1 < ICC_TRC_TABLE_LEN && forward[cursor + 1] < target {
            cursor += 1;
        }
        if cursor + 1 >= ICC_TRC_TABLE_LEN {
            *slot = 1.0;
            continue;
        }
        let y0 = forward[cursor];
        let y1 = forward[cursor + 1];
        let t = if y1 - y0 > 1e-7 {
            ((target - y0) / (y1 - y0)).clamp(0.0, 1.0)
        } else {
            0.0
        };
        *slot = ((cursor as f32 + t) / max_idx).clamp(0.0, 1.0);
    }
    inv
}

fn apply_vcgt_and_validate(
    mut data_3d: Vec<[f32; 3]>,
    vcgt: Option<&VcgtCurves>,
) -> Result<Vec<[f32; 3]>, IccParseError> {
    for rgb in &mut data_3d {
        if !rgb.iter().all(|v| v.is_finite()) {
            return Err(IccParseError::NonFiniteValue {
                stage: "output 3D LUT",
            });
        }
        let clamped = rgb.map(|v| v.clamp(0.0, 1.0));
        *rgb = match vcgt {
            Some(curves) => curves.apply(clamped),
            None => clamped,
        };
        if !rgb.iter().all(|v| v.is_finite()) {
            return Err(IccParseError::NonFiniteValue {
                stage: "vcgt-baked 3D LUT",
            });
        }
    }
    Ok(data_3d)
}

fn build_shaper_for_polarity(polarity: OutputIccPolarity) -> Vec<[f32; 3]> {
    match polarity {
        OutputIccPolarity::Sdr => {
            let denom = (SDR_SHAPER_LEN - 1) as f32;
            let inv_gamma = 1.0 / SDR_SHAPER_GAMMA;
            (0..SDR_SHAPER_LEN)
                .map(|i| {
                    let y = (i as f32 / denom).powf(inv_gamma).clamp(0.0, 1.0);
                    [y, y, y]
                })
                .collect()
        }
        OutputIccPolarity::Hdr => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use moxcms::{
        LutMultidimensionalType, LutStore, LutWarehouse, Matrix3d, Vector3d, WHITE_POINT_D50,
    };

    use super::*;
    use crate::hdr::color::{encode_sdr_oetf_scalar, linear_to_pq};
    use crate::hdr::icc_vcgt::{
        append_icc_tag, build_vcgt_formula_payload, build_vcgt_table_payload,
    };
    use kylver_tokens::hdr::SdrEotfMode;

    fn encode_srgb_with_desc(desc: &str) -> Vec<u8> {
        let mut p = ColorProfile::new_srgb();
        p.description = Some(ProfileText::PlainString(desc.to_owned()));
        p.encode().expect("encode sRGB")
    }

    fn encode_b2a_identity_v4() -> Vec<u8> {
        let mut profile = ColorProfile::new_srgb();
        profile.pcs = DataColorSpace::Xyz;
        profile.white_point = WHITE_POINT_D50.to_xyzd();
        profile.rendering_intent = RenderingIntent::Perceptual;
        profile.description = Some(ProfileText::PlainString("B2A Test Monitor".to_owned()));
        let srgb_to_xyz = matrix3d_to_mat3(profile.colorant_matrix()).expect("sRGB matrix");
        let xyz_to_srgb = invert_mat3(srgb_to_xyz).expect("inv sRGB");
        let size = 2usize;
        let max_idx = (size - 1) as f32;
        let scale_denom = 1.0 + 32767.0 / 32768.0;
        let mut clut = Vec::with_capacity(size * size * size * 3);
        for idx in 0..(size * size * size) {
            let x = (idx / (size * size)) as f32 / max_idx * scale_denom;
            let y = ((idx / size) % size) as f32 / max_idx * scale_denom;
            let z = (idx % size) as f32 / max_idx * scale_denom;
            let rgb = mul_mat3_vec3(xyz_to_srgb, [x, y, z]);
            for c in rgb {
                clut.push((c.clamp(0.0, 1.0) * 65_535.0).round() as u16);
            }
        }
        let identity_curve = ToneReprCurve::Parametric(vec![1.0]);
        let mut grid_points = [0u8; 16];
        grid_points[0] = size as u8;
        grid_points[1] = size as u8;
        grid_points[2] = size as u8;
        profile.lut_b_to_a_perceptual =
            Some(LutWarehouse::Multidimensional(LutMultidimensionalType {
                num_input_channels: 3,
                num_output_channels: 3,
                grid_points,
                clut: Some(LutStore::Store16(clut)),
                a_curves: vec![identity_curve.clone(); 3],
                b_curves: vec![identity_curve.clone(); 3],
                m_curves: vec![identity_curve; 3],
                matrix: Matrix3d::IDENTITY,
                bias: Vector3d::default(),
            }));
        profile.encode().expect("encode B2A profile")
    }

    #[test]
    fn compiles_matrix_trc_output_sdr_and_hdr() {
        let bytes = encode_srgb_with_desc("Studio SDR");
        let sdr = compile_output_icc_profile(&bytes, OutputIccPolarity::Sdr, 17)
            .expect("compile SDR output ICC");
        assert!(!sdr.used_b2a);
        assert!(sdr.output_is_encoded);
        assert_eq!(sdr.metadata.description.as_deref(), Some("Studio SDR"));
        assert!(sdr.metadata.primaries_xy.is_some());
        assert_eq!(sdr.lut.lut_3d_size(), 17);
        assert_eq!(sdr.lut.shaper_1d_size(), SDR_SHAPER_LEN);

        // White stays white and black stays black.
        assert_eq!(sdr.lut.entry_3d(0, 0, 0), Some([0.0, 0.0, 0.0]));
        let white = sdr.lut.entry_3d(16, 16, 16).expect("white corner");
        assert!(white.iter().all(|&c| (c - 1.0).abs() < 2e-2));

        // Mid-gray in SDR shaper space is 0.5^2.2 linear -> sRGB OETF encoded.
        let mid_actual = sdr.lut.entry_3d(8, 8, 8).expect("mid gray");
        let mid_expected =
            encode_sdr_oetf_scalar(0.5_f32.powf(SDR_SHAPER_GAMMA), SdrEotfMode::SrgbPiecewise);
        assert!((mid_actual[0] - mid_expected).abs() < 3e-2);

        let hdr = compile_output_icc_profile(&bytes, OutputIccPolarity::Hdr, 17)
            .expect("compile HDR output ICC");
        assert_eq!(hdr.lut.shaper_1d_size(), 0);
        assert_eq!(hdr.lut.entry_3d(0, 0, 0), Some([0.0, 0.0, 0.0]));
        let pq_white = linear_to_pq(1.0);
        let idx_white = (pq_white * 16.0).round() as usize;
        let sample = hdr
            .lut
            .entry_3d(idx_white, idx_white, idx_white)
            .expect("pq 1.0");
        assert!(sample.iter().all(|&c| (c - 1.0).abs() < 0.12));
    }

    #[test]
    fn compiles_b2a_output_profile_and_emits_progress() {
        let bytes = encode_b2a_identity_v4();
        let mut stages = Vec::new();
        let compiled = compile_output_icc_with_progress(
            &bytes,
            OutputIccPolarity::Sdr,
            17,
            &mut |stage, frac| stages.push((stage, frac)),
        )
        .expect("compile B2A output ICC");
        assert!(compiled.used_b2a);
        assert!(compiled.metadata.has_b2a);
        assert_eq!(
            compiled.metadata.description.as_deref(),
            Some("B2A Test Monitor")
        );
        assert!(!stages.is_empty());
        assert_eq!(stages.last().map(|s| s.1), Some(1.0));
        for pair in stages.windows(2) {
            assert!(pair[1].1 >= pair[0].1);
        }
        assert!(
            compiled
                .lut
                .data_3d()
                .iter()
                .flatten()
                .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
        );
    }

    #[test]
    fn bakes_vcgt_formula_and_table_into_output_lut() {
        let mut formula_bytes = encode_srgb_with_desc("VCGT Formula");
        append_icc_tag(
            &mut formula_bytes,
            b"vcgt",
            &build_vcgt_formula_payload([(1.0, 0.0, 0.5), (1.0, 0.0, 0.8), (1.0, 0.0, 1.0)]),
        );
        let compiled_f = compile_output_icc_profile(&formula_bytes, OutputIccPolarity::Sdr, 17)
            .expect("compile vcgt formula ICC");
        assert!(compiled_f.metadata.vcgt_present);
        let white_f = compiled_f.lut.entry_3d(16, 16, 16).expect("white");
        assert!((white_f[0] - 0.5).abs() < 2e-2);
        assert!((white_f[1] - 0.8).abs() < 2e-2);
        assert!((white_f[2] - 1.0).abs() < 2e-2);

        let mut table_bytes = encode_srgb_with_desc("VCGT Table");
        append_icc_tag(
            &mut table_bytes,
            b"vcgt",
            &build_vcgt_table_payload(1, &[0, 16384, 32768]),
        );
        let compiled_t = compile_output_icc_profile(&table_bytes, OutputIccPolarity::Sdr, 17)
            .expect("compile vcgt table ICC");
        assert!(compiled_t.metadata.vcgt_present);
        let white_t = compiled_t.lut.entry_3d(16, 16, 16).expect("white");
        assert!(white_t.iter().all(|&c| (c - 0.5).abs() < 2e-2));
    }

    #[test]
    fn cache_keys_by_sha256_polarity_and_lut_size() {
        let srgb = encode_srgb_with_desc("Monitor A");
        let p3 = ColorProfile::new_display_p3().encode().expect("encode P3");
        let mut cache = OutputIccLutCache::new();

        let (c1, hit1) = cache
            .get_or_compile(&srgb, OutputIccPolarity::Sdr, 17)
            .expect("compile sdr 17");
        assert!(!hit1);
        let (c2, hit2) = cache
            .get_or_compile(&srgb, OutputIccPolarity::Sdr, 17)
            .expect("cache hit sdr 17");
        assert!(hit2);
        assert!(Arc::ptr_eq(&c1.lut, &c2.lut));

        let (_, hit_hdr) = cache
            .get_or_compile(&srgb, OutputIccPolarity::Hdr, 17)
            .expect("compile hdr 17");
        assert!(!hit_hdr);

        let (_, hit_size) = cache
            .get_or_compile(&srgb, OutputIccPolarity::Sdr, 19)
            .expect("compile sdr 19");
        assert!(!hit_size);

        let (_, hit_other) = cache
            .get_or_compile(&p3, OutputIccPolarity::Sdr, 17)
            .expect("compile p3 17");
        assert!(!hit_other);
        assert_eq!(cache.len(), 4);
    }

    #[test]
    fn synthesizes_edid_icc_v4_that_round_trips() {
        let bytes = synthesize_edid_icc_v4("Dell U2723QE (EDID)", None, false)
            .expect("synthesize SDR EDID ICC");
        let meta = parse_icc_metadata(&bytes).expect("parse synthesized ICC");
        assert_eq!(meta.version, IccVersion::V4);
        assert_eq!(meta.profile_class, IccProfileClass::Display);
        assert_eq!(meta.description.as_deref(), Some("Dell U2723QE (EDID)"));
        let compiled = compile_output_icc_profile(&bytes, OutputIccPolarity::Sdr, 17)
            .expect("compile synthesized ICC");
        assert_eq!(compiled.lut.lut_3d_size(), 17);

        let p3_primaries = [[0.68, 0.32], [0.265, 0.69], [0.15, 0.06], [0.3127, 0.329]];
        let hdr_bytes = synthesize_edid_icc_v4("OLED HDR (EDID)", Some(p3_primaries), true)
            .expect("synthesize HDR EDID ICC");
        let hdr_meta = parse_icc_metadata(&hdr_bytes).expect("parse HDR synthesized ICC");
        assert_eq!(hdr_meta.description.as_deref(), Some("OLED HDR (EDID)"));
        let extracted = hdr_meta.primaries_xy.expect("primaries extracted");
        assert!((extracted[0][0] - 0.68).abs() < 5e-3);
    }

    #[test]
    fn rejects_invalid_lut_size_and_corrupt_profiles() {
        let bytes = encode_srgb_with_desc("Valid");
        assert!(matches!(
            compile_output_icc_profile(&bytes, OutputIccPolarity::Sdr, 8),
            Err(IccParseError::Unsupported { .. })
        ));
        assert!(matches!(
            parse_icc_metadata(&[0u8; 32]),
            Err(IccParseError::Malformed { .. })
        ));
        assert!(matches!(
            parse_icc_metadata(&vec![0u8; super::super::icc::MAX_ICC_SUPPORTED_BYTES + 1]),
            Err(IccParseError::Unsupported { .. })
        ));
    }
}
