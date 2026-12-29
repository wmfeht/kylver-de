// SPDX-License-Identifier: MIT

use std::fmt;

use moxcms::{
    ColorProfile, DataColorSpace, Layout, Matrix3d, ProfileClass, RenderingIntent, ToneReprCurve,
    TransformOptions, WHITE_POINT_D50, Xyzd,
};
use sha2::{Digest, Sha256};

use super::color::{
    BT2020_PRIMARIES, D65_WHITE, Mat3, bradford_adapt_xyz_matrix, invert_mat3, mul_mat3,
    mul_mat3_vec3, primaries_to_xyz_matrix, xy_to_xyz,
};
use super::lut::f32_to_f16_bits;

pub const MAX_ICC_BAD_SIZE_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_ICC_SUPPORTED_BYTES: usize = 4 * 1024 * 1024;
pub const ICC_TRC_TABLE_LEN: usize = 1024;
pub const ICC_LUT_3D_SIZE: usize = 33;
pub const ICC_D50_WHITE_XYZ: [f32; 3] = [0.9642, 1.0, 0.8249];

const ICC_HEADER_LEN: usize = 132;
const F16_ONE_BITS: u16 = 0x3c00;
const F16_MAX_FINITE: f32 = 65_504.0;
const PCS_XYZ_SCALE: f32 = 2.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IccVersion {
    V2,
    V4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IccProfileClass {
    Display,
    ColorSpace,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IccParseError {
    BadSize { bytes: usize, max_bytes: usize },
    Unsupported { reason: &'static str },
    Malformed { detail: String },
    NonFiniteValue { stage: &'static str },
}

impl fmt::Display for IccParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadSize { bytes, max_bytes } => {
                write!(f, "ICC profile size {bytes} bytes outside 1..={max_bytes}")
            }
            Self::Unsupported { reason } => write!(f, "unsupported ICC profile: {reason}"),
            Self::Malformed { detail } => write!(f, "malformed ICC profile: {detail}"),
            Self::NonFiniteValue { stage } => {
                write!(f, "non-finite value in ICC profile {stage}")
            }
        }
    }
}

impl std::error::Error for IccParseError {}

#[derive(Debug, Clone, PartialEq)]
pub struct IccMatrixTrc {
    rgb_to_bt2020: Mat3,
    trc_tables: Box<[[f32; ICC_TRC_TABLE_LEN]; 3]>,
}

impl IccMatrixTrc {
    #[must_use]
    pub const fn rgb_to_bt2020(&self) -> Mat3 {
        self.rgb_to_bt2020
    }

    #[must_use]
    pub fn trc_tables(&self) -> &[[f32; ICC_TRC_TABLE_LEN]; 3] {
        &self.trc_tables
    }

    #[must_use]
    pub fn evaluate(&self, rgb: [f32; 3]) -> [f32; 3] {
        let linear = [
            sample_trc_1d(&self.trc_tables[0], rgb[0]),
            sample_trc_1d(&self.trc_tables[1], rgb[1]),
            sample_trc_1d(&self.trc_tables[2], rgb[2]),
        ];
        mul_mat3_vec3(self.rgb_to_bt2020, linear)
    }

    #[must_use]
    pub fn pack_trc_rgba16f_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(ICC_TRC_TABLE_LEN * 8);
        let [red, green, blue] = &*self.trc_tables;
        for ((&r, &g), &b) in red.iter().zip(green).zip(blue) {
            out.extend_from_slice(&f32_to_f16_bits(r).to_le_bytes());
            out.extend_from_slice(&f32_to_f16_bits(g).to_le_bytes());
            out.extend_from_slice(&f32_to_f16_bits(b).to_le_bytes());
            out.extend_from_slice(&F16_ONE_BITS.to_le_bytes());
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct IccLut3d {
    size: usize,
    data_3d: Vec<[f32; 3]>,
}

impl IccLut3d {
    #[must_use]
    pub const fn size(&self) -> usize {
        self.size
    }

    #[must_use]
    pub fn data_3d(&self) -> &[[f32; 3]] {
        &self.data_3d
    }

    #[must_use]
    pub fn pack_3d_rgba16f(&self) -> Vec<[u16; 4]> {
        self.data_3d
            .iter()
            .map(|rgb| {
                [
                    f32_to_f16_bits(rgb[0]),
                    f32_to_f16_bits(rgb[1]),
                    f32_to_f16_bits(rgb[2]),
                    F16_ONE_BITS,
                ]
            })
            .collect()
    }

    #[must_use]
    pub fn pack_3d_rgba16f_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.data_3d.len() * 8);
        for rgb in &self.data_3d {
            out.extend_from_slice(&f32_to_f16_bits(rgb[0]).to_le_bytes());
            out.extend_from_slice(&f32_to_f16_bits(rgb[1]).to_le_bytes());
            out.extend_from_slice(&f32_to_f16_bits(rgb[2]).to_le_bytes());
            out.extend_from_slice(&F16_ONE_BITS.to_le_bytes());
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum IccTransform {
    MatrixTrc(IccMatrixTrc),
    Lut3d(IccLut3d),
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompiledIccProfile {
    digest: [u8; 32],
    version: IccVersion,
    profile_class: IccProfileClass,
    transform: IccTransform,
}

impl CompiledIccProfile {
    #[must_use]
    pub const fn digest(&self) -> [u8; 32] {
        self.digest
    }

    #[must_use]
    pub const fn version(&self) -> IccVersion {
        self.version
    }

    #[must_use]
    pub const fn profile_class(&self) -> IccProfileClass {
        self.profile_class
    }

    #[must_use]
    pub const fn transform(&self) -> &IccTransform {
        &self.transform
    }
}

pub fn parse_icc_profile(bytes: &[u8]) -> Result<CompiledIccProfile, IccParseError> {
    validate_icc_size(bytes.len())?;
    let profile = ColorProfile::new_from_slice(bytes).map_err(|err| IccParseError::Malformed {
        detail: err.to_string(),
    })?;
    let version = validate_icc_version(bytes)?;
    let profile_class = validate_profile_header(&profile)?;
    let transform = compile_transform(&profile)?;
    let digest = Sha256::digest(bytes).into();
    Ok(CompiledIccProfile {
        digest,
        version,
        profile_class,
        transform,
    })
}

pub(super) fn validate_icc_size(len: usize) -> Result<(), IccParseError> {
    if len == 0 || len > MAX_ICC_BAD_SIZE_BYTES {
        return Err(IccParseError::BadSize {
            bytes: len,
            max_bytes: MAX_ICC_BAD_SIZE_BYTES,
        });
    }
    if len > MAX_ICC_SUPPORTED_BYTES {
        return Err(IccParseError::Unsupported {
            reason: "ICC profile exceeds 4 MiB limit",
        });
    }
    Ok(())
}

pub(super) fn validate_icc_version(bytes: &[u8]) -> Result<IccVersion, IccParseError> {
    if bytes.len() < ICC_HEADER_LEN {
        return Err(IccParseError::Malformed {
            detail: "truncated ICC header".to_string(),
        });
    }
    match bytes[8] {
        2 => Ok(IccVersion::V2),
        4 => Ok(IccVersion::V4),
        _ => Err(IccParseError::Unsupported {
            reason: "only ICC v2 and v4 profiles are supported",
        }),
    }
}

pub(super) fn validate_profile_header(
    profile: &ColorProfile,
) -> Result<IccProfileClass, IccParseError> {
    let profile_class = match profile.profile_class {
        ProfileClass::DisplayDevice => IccProfileClass::Display,
        ProfileClass::ColorSpace => IccProfileClass::ColorSpace,
        _ => {
            return Err(IccParseError::Unsupported {
                reason: "only display (mntr) and color-space (spac) classes are supported",
            });
        }
    };
    if profile.color_space != DataColorSpace::Rgb {
        return Err(IccParseError::Unsupported {
            reason: "only RGB data color space profiles are supported",
        });
    }
    if !matches!(profile.pcs, DataColorSpace::Xyz | DataColorSpace::Lab) {
        return Err(IccParseError::Unsupported {
            reason: "only XYZ and Lab PCS profiles are supported",
        });
    }
    Ok(profile_class)
}

fn compile_transform(profile: &ColorProfile) -> Result<IccTransform, IccParseError> {
    if let Some(intent) = select_a2b_intent(profile) {
        return compile_lut3d_transform(profile, intent).map(IccTransform::Lut3d);
    }
    if profile.pcs == DataColorSpace::Xyz && profile.is_matrix_shaper() {
        return compile_matrix_trc_transform(profile).map(IccTransform::MatrixTrc);
    }
    Err(IccParseError::Unsupported {
        reason: "profile lacks supported matrix+TRC or A2B LUT tags",
    })
}

fn select_a2b_intent(profile: &ColorProfile) -> Option<RenderingIntent> {
    // Keep D50 PCS relative so moxcms does not un-adapt through wtpt.
    let preferred = match profile.rendering_intent {
        RenderingIntent::AbsoluteColorimetric => RenderingIntent::RelativeColorimetric,
        other => other,
    };
    let candidates = [
        (preferred, has_a2b_for_intent(profile, preferred)),
        (
            RenderingIntent::RelativeColorimetric,
            profile.lut_a_to_b_colorimetric.is_some(),
        ),
        (
            RenderingIntent::Perceptual,
            profile.lut_a_to_b_perceptual.is_some(),
        ),
        (
            RenderingIntent::Saturation,
            profile.lut_a_to_b_saturation.is_some(),
        ),
    ];
    candidates.into_iter().find(|(_, ok)| *ok).map(|(i, _)| i)
}

fn has_a2b_for_intent(profile: &ColorProfile, intent: RenderingIntent) -> bool {
    match intent {
        RenderingIntent::AbsoluteColorimetric | RenderingIntent::RelativeColorimetric => {
            profile.lut_a_to_b_colorimetric.is_some()
        }
        RenderingIntent::Perceptual => profile.lut_a_to_b_perceptual.is_some(),
        RenderingIntent::Saturation => profile.lut_a_to_b_saturation.is_some(),
    }
}

fn compile_matrix_trc_transform(profile: &ColorProfile) -> Result<IccMatrixTrc, IccParseError> {
    let rgb_to_xyz_d50 = matrix3d_to_mat3(profile.colorant_matrix())?;
    let rgb_to_bt2020 = colorant_d50_to_bt2020_matrix(rgb_to_xyz_d50)?;
    let (Some(red), Some(green), Some(blue)) =
        (&profile.red_trc, &profile.green_trc, &profile.blue_trc)
    else {
        return Err(IccParseError::Unsupported {
            reason: "missing RGB TRC tags",
        });
    };
    let trc_tables = Box::new([
        extract_trc_table(red)?,
        extract_trc_table(green)?,
        extract_trc_table(blue)?,
    ]);
    Ok(IccMatrixTrc {
        rgb_to_bt2020,
        trc_tables,
    })
}

pub(super) fn matrix3d_to_mat3(m: Matrix3d) -> Result<Mat3, IccParseError> {
    let mut out = [[0.0_f32; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            let v = m.v[r][c] as f32;
            if !v.is_finite() {
                return Err(IccParseError::NonFiniteValue {
                    stage: "colorant matrix",
                });
            }
            out[r][c] = v;
        }
    }
    if invert_mat3(out).is_none() {
        return Err(IccParseError::Malformed {
            detail: "singular colorant matrix".to_string(),
        });
    }
    Ok(out)
}

pub(super) fn d50_to_bt2020_matrix() -> Result<Mat3, IccParseError> {
    let xyz_to_bt2020 =
        invert_mat3(primaries_to_xyz_matrix(BT2020_PRIMARIES)).ok_or_else(|| {
            IccParseError::Malformed {
                detail: "BT.2020 primary matrix is singular".to_string(),
            }
        })?;
    let d50_to_d65 = bradford_adapt_xyz_matrix(ICC_D50_WHITE_XYZ, xy_to_xyz(D65_WHITE));
    let out = mul_mat3(xyz_to_bt2020, d50_to_d65);
    validate_mat3_finite(out, "D50-to-BT.2020 matrix")?;
    Ok(out)
}

fn colorant_d50_to_bt2020_matrix(rgb_to_xyz_d50: Mat3) -> Result<Mat3, IccParseError> {
    // Per ICC.1:2022, rXYZ/gXYZ/bXYZ are already adapted to the D50 PCS, not wtpt.
    let out = mul_mat3(d50_to_bt2020_matrix()?, rgb_to_xyz_d50);
    validate_mat3_finite(out, "D50-to-BT.2020 matrix")?;
    Ok(out)
}

fn validate_mat3_finite(m: Mat3, stage: &'static str) -> Result<(), IccParseError> {
    if m.iter().flatten().all(|v| v.is_finite()) {
        Ok(())
    } else {
        Err(IccParseError::NonFiniteValue { stage })
    }
}

pub(super) fn extract_trc_table(
    curve: &ToneReprCurve,
) -> Result<[f32; ICC_TRC_TABLE_LEN], IccParseError> {
    let evaluator = curve
        .make_linear_evaluator()
        .map_err(|err| IccParseError::Malformed {
            detail: err.to_string(),
        })?;
    let mut table = [0.0_f32; ICC_TRC_TABLE_LEN];
    let denom = (ICC_TRC_TABLE_LEN - 1) as f32;
    for (i, slot) in table.iter_mut().enumerate() {
        let x = i as f32 / denom;
        let y = evaluator.evaluate_value(x);
        if !y.is_finite() {
            return Err(IccParseError::NonFiniteValue { stage: "TRC table" });
        }
        *slot = y.clamp(0.0, 1.0);
    }
    Ok(table)
}

fn compile_lut3d_transform(
    profile: &ColorProfile,
    intent: RenderingIntent,
) -> Result<IccLut3d, IccParseError> {
    // Route through scaled D50 XYZ PCS because moxcms clamps non-extended RGB outputs to [0, 1].
    let dst = d50_xyz_pcs_profile();
    let options = TransformOptions {
        rendering_intent: intent,
        allow_use_cicp_transfer: false,
        prefer_fixed_point: false,
        ..TransformOptions::default()
    };
    let executor = profile
        .create_transform_f32(Layout::Rgb, &dst, Layout::Rgb, options)
        .map_err(|err| IccParseError::Malformed {
            detail: err.to_string(),
        })?;
    let src_samples = build_rgb_grid_samples(ICC_LUT_3D_SIZE);
    let mut xyz_scaled = vec![0.0_f32; src_samples.len()];
    executor
        .transform(&src_samples, &mut xyz_scaled)
        .map_err(|err| IccParseError::Malformed {
            detail: err.to_string(),
        })?;
    let d50_to_bt2020 = d50_to_bt2020_matrix()?;
    let data_3d = convert_scaled_xyz_to_bt2020(&xyz_scaled, d50_to_bt2020)?;
    Ok(IccLut3d {
        size: ICC_LUT_3D_SIZE,
        data_3d,
    })
}

fn d50_xyz_pcs_profile() -> ColorProfile {
    let mut profile = ColorProfile::new_bt2020();
    let linear = ToneReprCurve::Parametric(vec![1.0]);
    let scale = f64::from(PCS_XYZ_SCALE);
    profile.red_colorant = Xyzd {
        x: scale,
        y: 0.0,
        z: 0.0,
    };
    profile.green_colorant = Xyzd {
        x: 0.0,
        y: scale,
        z: 0.0,
    };
    profile.blue_colorant = Xyzd {
        x: 0.0,
        y: 0.0,
        z: scale,
    };
    profile.red_trc = Some(linear.clone());
    profile.green_trc = Some(linear.clone());
    profile.blue_trc = Some(linear);
    profile.white_point = WHITE_POINT_D50.to_xyzd();
    profile.chromatic_adaptation = None;
    profile.cicp = None;
    profile
}

fn convert_scaled_xyz_to_bt2020(
    flat_xyz_scaled: &[f32],
    d50_to_bt2020: Mat3,
) -> Result<Vec<[f32; 3]>, IccParseError> {
    let mut flat_bt2020 = Vec::with_capacity(flat_xyz_scaled.len());
    let (triplets, _) = flat_xyz_scaled.as_chunks::<3>();
    for &scaled in triplets {
        let xyz = [
            scaled[0] * PCS_XYZ_SCALE,
            scaled[1] * PCS_XYZ_SCALE,
            scaled[2] * PCS_XYZ_SCALE,
        ];
        flat_bt2020.extend_from_slice(&mul_mat3_vec3(d50_to_bt2020, xyz));
    }
    collect_finite_triplets(&flat_bt2020)
}

fn build_rgb_grid_samples(size: usize) -> Vec<f32> {
    let mut samples = Vec::with_capacity(size * size * size * 3);
    let denom = (size - 1) as f32;
    for b in 0..size {
        let bf = b as f32 / denom;
        for g in 0..size {
            let gf = g as f32 / denom;
            for r in 0..size {
                let rf = r as f32 / denom;
                samples.extend_from_slice(&[rf, gf, bf]);
            }
        }
    }
    samples
}

fn collect_finite_triplets(flat: &[f32]) -> Result<Vec<[f32; 3]>, IccParseError> {
    let (triplets, _) = flat.as_chunks::<3>();
    let mut out = Vec::with_capacity(triplets.len());
    for &rgb in triplets {
        if !rgb
            .iter()
            .all(|v| v.is_finite() && v.abs() <= F16_MAX_FINITE)
        {
            return Err(IccParseError::NonFiniteValue { stage: "3D LUT" });
        }
        out.push(rgb);
    }
    Ok(out)
}

pub(super) fn sample_trc_1d(table: &[f32; ICC_TRC_TABLE_LEN], value: f32) -> f32 {
    if !value.is_finite() {
        return 0.0;
    }
    let clamped = value.clamp(0.0, 1.0);
    let pos = clamped * (ICC_TRC_TABLE_LEN - 1) as f32;
    let i0 = pos.floor() as usize;
    let i1 = (i0 + 1).min(ICC_TRC_TABLE_LEN - 1);
    let t = pos - i0 as f32;
    table[i0] + (table[i1] - table[i0]) * t
}

#[cfg(test)]
mod tests {
    use kylver_tokens::hdr::SdrEotfMode;
    use moxcms::{Lab, LutMultidimensionalType, LutStore, LutWarehouse, Vector3d, Xyz};

    use super::*;
    use crate::hdr::color::{
        decode_sdr_eotf_scalar, display_p3_to_bt2020_matrix, rec709_to_bt2020_matrix,
    };

    fn assert_vec3_close(actual: [f32; 3], expected: [f32; 3], tol: f32) {
        for i in 0..3 {
            assert!(
                (actual[i] - expected[i]).abs() <= tol,
                "channel {i}: actual={} expected={} (tol={tol})",
                actual[i],
                expected[i]
            );
        }
    }

    fn assert_mat3_close(actual: Mat3, expected: Mat3, tol: f32) {
        for r in 0..3 {
            for c in 0..3 {
                assert!(
                    (actual[r][c] - expected[r][c]).abs() <= tol,
                    "entry [{r}][{c}]: actual={} expected={} (tol={tol})",
                    actual[r][c],
                    expected[r][c]
                );
            }
        }
    }

    fn encode_srgb_v4() -> Vec<u8> {
        ColorProfile::new_srgb()
            .encode()
            .expect("encode sRGB profile")
    }

    fn encode_display_p3_v4() -> Vec<u8> {
        ColorProfile::new_display_p3()
            .encode()
            .expect("encode Display-P3 profile")
    }

    fn encode_pcs_clut_triplet(xyz: [f32; 3], pcs: DataColorSpace) -> [u16; 3] {
        let scale_denom = 1.0 + 32767.0 / 32768.0;
        let scaled = [
            xyz[0] / scale_denom,
            xyz[1] / scale_denom,
            xyz[2] / scale_denom,
        ];
        let encoded = match pcs {
            DataColorSpace::Lab => {
                let lab = Lab::from_pcs_xyz(Xyz::new(scaled[0], scaled[1], scaled[2]));
                [lab.l, lab.a, lab.b]
            }
            _ => scaled,
        };
        encoded.map(|c| (c.clamp(0.0, 1.0) * 65535.0).round() as u16)
    }

    fn build_a2b_srgb_clut(srgb_matrix: Mat3, size: usize, pcs: DataColorSpace) -> Vec<u16> {
        let max_idx = (size - 1) as f32;
        let mut clut = Vec::with_capacity(size * size * size * 3);
        for idx in 0..(size * size * size) {
            let r = (idx / (size * size)) as f32 / max_idx;
            let g = ((idx / size) % size) as f32 / max_idx;
            let b = (idx % size) as f32 / max_idx;
            let xyz = mul_mat3_vec3(srgb_matrix, [r, g, b]);
            clut.extend_from_slice(&encode_pcs_clut_triplet(xyz, pcs));
        }
        clut
    }

    fn make_a2b_warehouse(clut_size: usize, clut: Vec<u16>) -> LutWarehouse {
        let identity_curve = ToneReprCurve::Parametric(vec![1.0]);
        let mut grid_points = [0u8; 16];
        grid_points[0] = clut_size as u8;
        grid_points[1] = clut_size as u8;
        grid_points[2] = clut_size as u8;
        LutWarehouse::Multidimensional(LutMultidimensionalType {
            num_input_channels: 3,
            num_output_channels: 3,
            grid_points,
            clut: Some(LutStore::Store16(clut)),
            a_curves: vec![identity_curve.clone(); 3],
            b_curves: vec![identity_curve.clone(); 3],
            m_curves: vec![identity_curve; 3],
            matrix: Matrix3d::IDENTITY,
            bias: Vector3d::default(),
        })
    }

    fn encode_a2b_lut_v4(pcs: DataColorSpace) -> Vec<u8> {
        let mut profile = ColorProfile::new_srgb();
        let srgb_matrix = matrix3d_to_mat3(profile.colorant_matrix()).expect("sRGB matrix");
        let clut = build_a2b_srgb_clut(srgb_matrix, 2, pcs);
        profile.pcs = pcs;
        profile.white_point = WHITE_POINT_D50.to_xyzd();
        profile.rendering_intent = RenderingIntent::Perceptual;
        profile.lut_a_to_b_perceptual = Some(make_a2b_warehouse(2, clut));
        profile.encode().expect("encode A2B LUT profile")
    }

    fn assert_srgb_lut_corners(lut: &IccLut3d, tol: f32) {
        let srgb_to_bt2020 = rec709_to_bt2020_matrix();
        let n = ICC_LUT_3D_SIZE - 1;
        let corners = [
            (0, [0.0, 0.0, 0.0]),
            (lut.data_3d().len() - 1, [1.0, 1.0, 1.0]),
            (n, mul_mat3_vec3(srgb_to_bt2020, [1.0, 0.0, 0.0])),
            (
                n * ICC_LUT_3D_SIZE,
                mul_mat3_vec3(srgb_to_bt2020, [0.0, 1.0, 0.0]),
            ),
            (
                n * ICC_LUT_3D_SIZE * ICC_LUT_3D_SIZE,
                mul_mat3_vec3(srgb_to_bt2020, [0.0, 0.0, 1.0]),
            ),
        ];
        for (idx, expected) in corners {
            assert_vec3_close(lut.data_3d()[idx], expected, tol);
        }
    }

    fn patch_header_bytes(mut bytes: Vec<u8>, offset: usize, value: &[u8]) -> Vec<u8> {
        bytes[offset..offset + value.len()].copy_from_slice(value);
        bytes
    }

    #[test]
    fn parses_v4_srgb_matrix_trc_profile() {
        let bytes = encode_srgb_v4();
        let compiled = parse_icc_profile(&bytes).expect("valid sRGB ICC");
        assert_eq!(compiled.version(), IccVersion::V4);
        assert_eq!(compiled.profile_class(), IccProfileClass::Display);
        let IccTransform::MatrixTrc(mt) = compiled.transform() else {
            panic!("expected matrix+TRC fast path");
        };
        assert_mat3_close(mt.rgb_to_bt2020(), rec709_to_bt2020_matrix(), 2e-3);
        assert_vec3_close(mt.evaluate([1.0, 1.0, 1.0]), [1.0, 1.0, 1.0], 2e-3);
        assert_vec3_close(mt.evaluate([0.0, 0.0, 0.0]), [0.0, 0.0, 0.0], 1e-5);
        let mid_expected = decode_sdr_eotf_scalar(0.5, SdrEotfMode::SrgbPiecewise);
        let mid_actual = mt.trc_tables()[0][512];
        assert!(
            (mid_actual - mid_expected).abs() < 2e-3,
            "mid TRC actual={mid_actual} expected={mid_expected}"
        );
        assert_eq!(mt.pack_trc_rgba16f_bytes().len(), ICC_TRC_TABLE_LEN * 8);
    }

    #[test]
    fn parses_v4_display_p3_matrix_trc_profile() {
        let bytes = encode_display_p3_v4();
        let compiled = parse_icc_profile(&bytes).expect("valid Display-P3 ICC");
        let IccTransform::MatrixTrc(mt) = compiled.transform() else {
            panic!("expected matrix+TRC fast path");
        };
        assert_mat3_close(mt.rgb_to_bt2020(), display_p3_to_bt2020_matrix(), 2e-3);
        assert_vec3_close(mt.evaluate([1.0, 1.0, 1.0]), [1.0, 1.0, 1.0], 2e-3);
    }

    #[test]
    fn matrix_trc_adapts_from_d50_pcs_not_media_white() {
        let mut profile = ColorProfile::new_srgb();
        profile.media_white_point = Some(Xyzd {
            x: 1.0985,
            y: 1.0,
            z: 0.3558,
        });
        let bytes = profile.encode().expect("encode sRGB with warm wtpt");
        let compiled = parse_icc_profile(&bytes).expect("valid profile");
        let IccTransform::MatrixTrc(mt) = compiled.transform() else {
            panic!("expected matrix+TRC fast path");
        };
        assert_vec3_close(mt.evaluate([1.0, 1.0, 1.0]), [1.0, 1.0, 1.0], 2e-3);
    }

    #[test]
    fn accepts_v2_and_colorspace_class_profiles() {
        let bytes = patch_header_bytes(encode_srgb_v4(), 8, &[0x02, 0x40, 0x00, 0x00]);
        let bytes = patch_header_bytes(bytes, 12, b"spac");
        let compiled = parse_icc_profile(&bytes).expect("valid v2 spac profile");
        assert_eq!(compiled.version(), IccVersion::V2);
        assert_eq!(compiled.profile_class(), IccProfileClass::ColorSpace);
    }

    #[test]
    fn compiles_a2b_lut_profile_to_33_cubed_lut() {
        let bytes = encode_a2b_lut_v4(DataColorSpace::Xyz);
        let compiled = parse_icc_profile(&bytes).expect("valid A2B LUT ICC");
        let IccTransform::Lut3d(lut) = compiled.transform() else {
            panic!("expected 3D LUT path");
        };
        assert_eq!(lut.size(), ICC_LUT_3D_SIZE);
        assert_eq!(lut.data_3d().len(), ICC_LUT_3D_SIZE.pow(3));
        assert_eq!(lut.pack_3d_rgba16f().len(), ICC_LUT_3D_SIZE.pow(3));
        assert_eq!(
            lut.pack_3d_rgba16f_bytes().len(),
            ICC_LUT_3D_SIZE.pow(3) * 8
        );
        assert_srgb_lut_corners(lut, 2e-2);
    }

    #[test]
    fn a2b_absolute_colorimetric_uses_d50_relative_white() {
        let mut profile = ColorProfile::new_srgb();
        let srgb_matrix = matrix3d_to_mat3(profile.colorant_matrix()).expect("sRGB matrix");
        let clut = build_a2b_srgb_clut(srgb_matrix, 2, DataColorSpace::Xyz);
        profile.pcs = DataColorSpace::Xyz;
        profile.white_point = WHITE_POINT_D50.to_xyzd();
        profile.media_white_point = Some(Xyzd {
            x: 1.0985,
            y: 1.0,
            z: 0.3558,
        });
        profile.rendering_intent = RenderingIntent::AbsoluteColorimetric;
        profile.lut_a_to_b_colorimetric = Some(make_a2b_warehouse(2, clut));
        let bytes = profile.encode().expect("encode A2B abs-col profile");
        let compiled = parse_icc_profile(&bytes).expect("parse A2B abs-col profile");
        let IccTransform::Lut3d(lut) = compiled.transform() else {
            panic!("expected 3D LUT path");
        };
        let white = lut.data_3d()[lut.data_3d().len() - 1];
        assert_vec3_close(white, [1.0, 1.0, 1.0], 2e-2);
    }

    #[test]
    fn a2b_out_of_bt2020_preserves_negative_channels() {
        let mut profile = ColorProfile::new_srgb();
        let scale_denom = 1.0 + 32767.0 / 32768.0;
        let out_of_gamut_xyz = [0.0_f32, 0.8, 0.0];
        let mut clut = Vec::with_capacity(2 * 2 * 2 * 3);
        for idx in 0..8usize {
            let r = idx / 4;
            let g = (idx / 2) % 2;
            let b = idx % 2;
            let xyz = if (r, g, b) == (0, 1, 0) {
                out_of_gamut_xyz
            } else {
                [r as f32 * 0.5, g as f32 * 0.5, b as f32 * 0.5]
            };
            for c in xyz {
                let scaled = (c / scale_denom).clamp(0.0, 1.0);
                clut.push((scaled * 65535.0).round() as u16);
            }
        }
        profile.pcs = DataColorSpace::Xyz;
        profile.white_point = WHITE_POINT_D50.to_xyzd();
        profile.rendering_intent = RenderingIntent::Perceptual;
        profile.lut_a_to_b_perceptual = Some(make_a2b_warehouse(2, clut));
        let bytes = profile.encode().expect("encode out-of-gamut A2B profile");
        let compiled = parse_icc_profile(&bytes).expect("parse out-of-gamut A2B profile");
        let IccTransform::Lut3d(lut) = compiled.transform() else {
            panic!("expected 3D LUT path");
        };
        let green_idx = (ICC_LUT_3D_SIZE - 1) * ICC_LUT_3D_SIZE;
        let sample = lut.data_3d()[green_idx];
        assert!(
            sample[0] < -0.1,
            "expected negative BT.2020 red channel for out-of-gamut green, got {sample:?}"
        );
        let packed = lut.pack_3d_rgba16f()[green_idx];
        assert_ne!(
            packed[0] & 0x8000,
            0,
            "expected negative f16 sign bit for channel 0, got 0x{:04x}",
            packed[0]
        );
    }

    #[test]
    fn compiles_a2b_lab_pcs_profile_to_33_cubed_lut() {
        let bytes = encode_a2b_lut_v4(DataColorSpace::Lab);
        let compiled = parse_icc_profile(&bytes).expect("valid Lab A2B LUT ICC");
        let IccTransform::Lut3d(lut) = compiled.transform() else {
            panic!("expected 3D LUT path");
        };
        assert_srgb_lut_corners(lut, 3e-2);
    }

    #[test]
    fn sha256_digest_is_deterministic_and_sensitive() {
        let srgb = encode_srgb_v4();
        let p3 = encode_display_p3_v4();
        let first = parse_icc_profile(&srgb).expect("parse sRGB");
        let second = parse_icc_profile(&srgb).expect("re-parse sRGB");
        let other = parse_icc_profile(&p3).expect("parse P3");
        let expected: [u8; 32] = Sha256::digest(&srgb).into();
        assert_eq!(first.digest(), expected);
        assert_eq!(first.digest(), second.digest());
        assert_ne!(first.digest(), other.digest());
    }

    #[test]
    fn rejects_size_guard_violations() {
        assert!(matches!(
            parse_icc_profile(&[]),
            Err(IccParseError::BadSize { bytes: 0, .. })
        ));
        let over_supported = vec![0u8; MAX_ICC_SUPPORTED_BYTES + 1];
        assert!(matches!(
            parse_icc_profile(&over_supported),
            Err(IccParseError::Unsupported { .. })
        ));
        let over_bad_size = vec![0u8; MAX_ICC_BAD_SIZE_BYTES + 1];
        assert!(matches!(
            parse_icc_profile(&over_bad_size),
            Err(IccParseError::BadSize { .. })
        ));
    }

    #[test]
    fn rejects_unsupported_classes_spaces_versions_and_corrupt_data() {
        let base = encode_srgb_v4();
        let cases = [
            (12, b"link".as_slice()),
            (12, b"abst".as_slice()),
            (12, b"scnr".as_slice()),
            (12, b"prtr".as_slice()),
            (16, b"CMYK".as_slice()),
            (16, b"GRAY".as_slice()),
            (16, b"Lab ".as_slice()),
            (8, &[0x03, 0x00, 0x00, 0x00]),
        ];
        for (offset, replacement) in cases {
            let mutated = patch_header_bytes(base.clone(), offset, replacement);
            assert!(
                matches!(
                    parse_icc_profile(&mutated),
                    Err(IccParseError::Unsupported { .. })
                ),
                "expected Unsupported for offset={offset} replacement={replacement:?}"
            );
        }
        let v5 = patch_header_bytes(base.clone(), 8, &[0x05, 0x00, 0x00, 0x00]);
        assert!(matches!(
            parse_icc_profile(&v5),
            Err(IccParseError::Malformed { .. })
        ));
        assert!(matches!(
            parse_icc_profile(&[0xde, 0xad, 0xbe, 0xef]),
            Err(IccParseError::Malformed { .. })
        ));
        let corrupt_large = vec![0xaa; ICC_HEADER_LEN + 64];
        assert!(matches!(
            parse_icc_profile(&corrupt_large),
            Err(IccParseError::Malformed { .. })
        ));
        let bad_sig = patch_header_bytes(base, 36, b"NOPE");
        assert!(matches!(
            parse_icc_profile(&bad_sig),
            Err(IccParseError::Malformed { .. })
        ));
    }

    #[test]
    fn rejects_non_finite_values() {
        let mut bad_matrix = Matrix3d::IDENTITY;
        bad_matrix.v[0][0] = f64::NAN;
        assert!(matches!(
            matrix3d_to_mat3(bad_matrix),
            Err(IccParseError::NonFiniteValue { .. })
        ));
        assert!(matches!(
            collect_finite_triplets(&[0.0, f32::INFINITY, 0.0]),
            Err(IccParseError::NonFiniteValue { .. })
        ));
        assert!(matches!(
            collect_finite_triplets(&[0.0, 65_505.0, 0.0]),
            Err(IccParseError::NonFiniteValue { stage: "3D LUT" })
        ));
        assert!(matches!(
            collect_finite_triplets(&[-65_505.0, 0.0, 0.0]),
            Err(IccParseError::NonFiniteValue { stage: "3D LUT" })
        ));
        assert_eq!(
            collect_finite_triplets(&[-65_504.0, 0.0, 65_504.0]),
            Ok(vec![[-65_504.0, 0.0, 65_504.0]])
        );
        assert!(matches!(
            matrix3d_to_mat3(Matrix3d::default()),
            Err(IccParseError::Malformed { .. })
        ));
    }

    #[test]
    fn sample_trc_1d_guards_non_finite_inputs() {
        let mut table = [0.0_f32; ICC_TRC_TABLE_LEN];
        for (i, slot) in table.iter_mut().enumerate() {
            *slot = i as f32 / (ICC_TRC_TABLE_LEN - 1) as f32;
        }
        assert_eq!(sample_trc_1d(&table, f32::NAN), 0.0);
        assert_eq!(sample_trc_1d(&table, f32::INFINITY), 0.0);
        assert_eq!(sample_trc_1d(&table, f32::NEG_INFINITY), 0.0);
        assert_eq!(sample_trc_1d(&table, -0.5), 0.0);
        assert_eq!(sample_trc_1d(&table, 1.5), 1.0);
        let bytes = encode_srgb_v4();
        let compiled = parse_icc_profile(&bytes).expect("valid sRGB ICC");
        let IccTransform::MatrixTrc(mt) = compiled.transform() else {
            panic!("expected matrix+TRC fast path");
        };
        let evaluated = mt.evaluate([f32::NAN, 0.0, 0.0]);
        assert!(
            evaluated.iter().all(|v| v.is_finite()),
            "expected finite output for NaN input, got {evaluated:?}"
        );
        assert_vec3_close(evaluated, [0.0, 0.0, 0.0], 1e-6);
    }
}
