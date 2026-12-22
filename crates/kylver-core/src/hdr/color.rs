// SPDX-License-Identifier: MIT

//! Colorimetric matrices, Bradford Night Light adaptation, ST 2084 PQ, BT.2390-10 EETF, and SDR
//! EOTF/OETF helpers shared across compositor CPU encoders and GPU uniform preparation.

use kylver_tokens::hdr::{SdrEotfMode, SdrGamutMapping};

/// Row-major 3×3 floating-point matrix.
pub type Mat3 = [[f32; 3]; 3];

/// CIE 1931 xy chromaticity coordinates for a primary color or white point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChromaticityXy {
    /// CIE `x` coordinate.
    pub x: f32,
    /// CIE `y` coordinate.
    pub y: f32,
}

/// RGB primary and reference white CIE 1931 xy chromaticities defining a color space.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorPrimaries {
    /// Red primary chromaticity.
    pub red: ChromaticityXy,
    /// Green primary chromaticity.
    pub green: ChromaticityXy,
    /// Blue primary chromaticity.
    pub blue: ChromaticityXy,
    /// Reference white point chromaticity.
    pub white: ChromaticityXy,
}

/// Standard D65 white point (`x = 0.3127, y = 0.3290`).
pub const D65_WHITE: ChromaticityXy = ChromaticityXy {
    x: 0.3127,
    y: 0.3290,
};

/// ITU-R BT.709 / sRGB primaries with D65 white point.
pub const REC709_PRIMARIES: ColorPrimaries = ColorPrimaries {
    red: ChromaticityXy {
        x: 0.6400,
        y: 0.3300,
    },
    green: ChromaticityXy {
        x: 0.3000,
        y: 0.6000,
    },
    blue: ChromaticityXy {
        x: 0.1500,
        y: 0.0600,
    },
    white: D65_WHITE,
};

/// Display-P3 primaries with D65 white point.
pub const DISPLAY_P3_PRIMARIES: ColorPrimaries = ColorPrimaries {
    red: ChromaticityXy {
        x: 0.6800,
        y: 0.3200,
    },
    green: ChromaticityXy {
        x: 0.2650,
        y: 0.6900,
    },
    blue: ChromaticityXy {
        x: 0.1500,
        y: 0.0600,
    },
    white: D65_WHITE,
};

/// ITU-R BT.2020 primaries with D65 white point.
pub const BT2020_PRIMARIES: ColorPrimaries = ColorPrimaries {
    red: ChromaticityXy {
        x: 0.7080,
        y: 0.2920,
    },
    green: ChromaticityXy {
        x: 0.1700,
        y: 0.7970,
    },
    blue: ChromaticityXy {
        x: 0.1310,
        y: 0.0460,
    },
    white: D65_WHITE,
};

/// SMPTE ST 2084 peak reference luminance in cd/m².
pub const PQ_MAX_NITS: f32 = 10_000.0;

const PQ_M1: f64 = 2610.0 / 16384.0;
const PQ_M2: f64 = 2523.0 / 4096.0 * 128.0;
const PQ_C1: f64 = 3424.0 / 4096.0;
const PQ_C2: f64 = 2413.0 / 4096.0 * 32.0;
const PQ_C3: f64 = 2392.0 / 4096.0 * 32.0;

const BT2390_BLACK_BYPASS_NITS: f32 = 0.0005;
const BT2390_ZERO_INPUT_NITS: f32 = 1e-6;
const BT2390_MAX_MIN_LUM: f32 = 0.25;
const BT1886_GAMMA: f32 = 2.4;
const BT1886_MIN_SPAN_NITS: f32 = 1e-4;

const HLG_A: f32 = 0.178_832_77;
const HLG_B: f32 = 0.284_668_92;
const HLG_C: f32 = 0.559_910_7;
const BT2020_LUMA: [f32; 3] = [0.2627, 0.6780, 0.0593];

const OKLAB_M1: Mat3 = [
    [0.818_933, 0.361_866_75, -0.128_859_72],
    [0.032_984_544, 0.929_311_9, 0.036_145_64],
    [0.048_200_3, 0.264_366_27, 0.633_851_7],
];

const OKLAB_M1_INV: Mat3 = [
    [1.227_013_8, -0.557_8, 0.281_256_14],
    [-0.040_580_18, 1.112_256_9, -0.071_676_68],
    [-0.076_381_28, -0.421_481_97, 1.586_163_2],
];

const OKLAB_M2: Mat3 = [
    [0.210_454_26, 0.793_617_8, -0.004_072_047],
    [1.977_998_5, -2.428_592_2, 0.450_593_7],
    [0.025_904_037, 0.782_771_77, -0.808_675_77],
];

const OKLAB_M2_INV: Mat3 = [
    [0.999_999_99, 0.396_337_8, 0.215_803_76],
    [1.000_000_0, -0.105_561_34, -0.063_854_17],
    [1.000_000_0, -0.089_484_18, -1.291_485_5],
];

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "re-exported from hdr module on integration")
)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Oklab {
    pub l: f32,
    pub a: f32,
    pub b: f32,
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "re-exported from hdr module on integration")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GamutMappingIntent {
    Perceptual,
    Relative,
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "re-exported from hdr module on integration")
)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GamutCompressionTarget {
    pub bt2020_to_dst: Mat3,
    pub intent: GamutMappingIntent,
    pub unclipped_hdr_passthrough: bool,
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "re-exported from hdr module on integration")
)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HlgDisplayRange {
    pub min_lum_nits: f32,
    pub peak_nits: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LuminanceRange {
    pub min_nits: f32,
    pub max_nits: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bt2390Range {
    pub source: LuminanceRange,
    pub target: LuminanceRange,
}

struct Bt2390Params {
    e_lb: f32,
    span: f32,
    min_lum: f32,
    max_lum: f32,
}

const BRADFORD_FWD: Mat3 = [
    [0.8951, 0.2664, -0.1614],
    [-0.7502, 1.7135, 0.0367],
    [0.0389, -0.0685, 1.0296],
];

const BRADFORD_INV: Mat3 = [
    [0.9869929, -0.1470543, 0.1599627],
    [0.4323053, 0.5183603, 0.0492912],
    [-0.0085287, 0.0400428, 0.9684867],
];

/// Returns the 3×3 identity matrix.
#[must_use]
pub const fn identity_mat3() -> Mat3 {
    [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
}

/// Multiplies two row-major 3×3 matrices (`a * b`).
#[must_use]
pub fn mul_mat3(a: Mat3, b: Mat3) -> Mat3 {
    let mut out = [[0.0_f32; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            out[r][c] = a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c];
        }
    }
    out
}

/// Multiplies a row-major 3×3 matrix by a column vector `v`.
#[must_use]
pub fn mul_mat3_vec3(m: Mat3, v: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

/// Inverts a row-major 3×3 matrix, returning `None` if singular.
#[must_use]
pub fn invert_mat3(m: Mat3) -> Option<Mat3> {
    let c00 = m[1][1] * m[2][2] - m[1][2] * m[2][1];
    let c01 = m[1][2] * m[2][0] - m[1][0] * m[2][2];
    let c02 = m[1][0] * m[2][1] - m[1][1] * m[2][0];
    let det = m[0][0] * c00 + m[0][1] * c01 + m[0][2] * c02;
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    let inv = 1.0 / det;
    Some([
        [
            c00 * inv,
            (m[0][2] * m[2][1] - m[0][1] * m[2][2]) * inv,
            (m[0][1] * m[1][2] - m[0][2] * m[1][1]) * inv,
        ],
        [
            c01 * inv,
            (m[0][0] * m[2][2] - m[0][2] * m[2][0]) * inv,
            (m[0][2] * m[1][0] - m[0][0] * m[1][2]) * inv,
        ],
        [
            c02 * inv,
            (m[0][1] * m[2][0] - m[0][0] * m[2][1]) * inv,
            (m[0][0] * m[1][1] - m[0][1] * m[1][0]) * inv,
        ],
    ])
}

/// Converts CIE 1931 xy chromaticity coordinates to XYZ tristimulus with `Y = 1.0`.
#[must_use]
pub fn xy_to_xyz(xy: ChromaticityXy) -> [f32; 3] {
    let y = xy.y.max(1e-6);
    [xy.x / y, 1.0, (1.0 - xy.x - xy.y) / y]
}

/// Derives the row-major linear RGB -> CIE XYZ matrix from [`ColorPrimaries`].
#[must_use]
pub fn primaries_to_xyz_matrix(primaries: ColorPrimaries) -> Mat3 {
    let r = xy_to_xyz(primaries.red);
    let g = xy_to_xyz(primaries.green);
    let b = xy_to_xyz(primaries.blue);
    let w = xy_to_xyz(primaries.white);
    let basis = [[r[0], g[0], b[0]], [r[1], g[1], b[1]], [r[2], g[2], b[2]]];
    let Some(inv_basis) = invert_mat3(basis) else {
        return identity_mat3();
    };
    let s = mul_mat3_vec3(inv_basis, w);
    [
        [r[0] * s[0], g[0] * s[1], b[0] * s[2]],
        [r[1] * s[0], g[1] * s[1], b[1] * s[2]],
        [r[2] * s[0], g[2] * s[1], b[2] * s[2]],
    ]
}

/// Computes the Bradford chromatic adaptation matrix in XYZ space from `src_white` to `dst_white`.
#[must_use]
pub fn bradford_adapt_xyz_matrix(src_white: [f32; 3], dst_white: [f32; 3]) -> Mat3 {
    let src_cone = mul_mat3_vec3(BRADFORD_FWD, src_white);
    let dst_cone = mul_mat3_vec3(BRADFORD_FWD, dst_white);
    let scale = [
        dst_cone[0] / src_cone[0].max(1e-6),
        dst_cone[1] / src_cone[1].max(1e-6),
        dst_cone[2] / src_cone[2].max(1e-6),
    ];
    let diag = [
        [scale[0], 0.0, 0.0],
        [0.0, scale[1], 0.0],
        [0.0, 0.0, scale[2]],
    ];
    mul_mat3(BRADFORD_INV, mul_mat3(diag, BRADFORD_FWD))
}

/// Computes the linear RGB -> linear BT.2020 matrix for arbitrary source primaries (with Bradford
/// chromatic adaptation when the source white point differs from D65).
#[must_use]
pub fn primaries_to_bt2020_matrix(src: ColorPrimaries) -> Mat3 {
    let src_to_xyz = primaries_to_xyz_matrix(src);
    let bt2020_to_xyz = primaries_to_xyz_matrix(BT2020_PRIMARIES);
    let Some(xyz_to_bt2020) = invert_mat3(bt2020_to_xyz) else {
        return identity_mat3();
    };
    let same_white =
        (src.white.x - D65_WHITE.x).abs() < 1e-5 && (src.white.y - D65_WHITE.y).abs() < 1e-5;
    if same_white {
        mul_mat3(xyz_to_bt2020, src_to_xyz)
    } else {
        let adapt = bradford_adapt_xyz_matrix(xy_to_xyz(src.white), xy_to_xyz(D65_WHITE));
        mul_mat3(xyz_to_bt2020, mul_mat3(adapt, src_to_xyz))
    }
}

/// Returns the linear BT.2020 -> linear Rec.709 matrix.
#[must_use]
pub fn bt2020_to_rec709_matrix() -> Mat3 {
    let bt2020_to_xyz = primaries_to_xyz_matrix(BT2020_PRIMARIES);
    let rec709_to_xyz = primaries_to_xyz_matrix(REC709_PRIMARIES);
    invert_mat3(rec709_to_xyz).map_or_else(identity_mat3, |xyz_to_709| {
        mul_mat3(xyz_to_709, bt2020_to_xyz)
    })
}

/// Returns the linear Rec.709 -> linear BT.2020 matrix.
#[must_use]
pub fn rec709_to_bt2020_matrix() -> Mat3 {
    primaries_to_bt2020_matrix(REC709_PRIMARIES)
}

/// Returns the linear Display-P3 -> linear BT.2020 matrix.
#[must_use]
pub fn display_p3_to_bt2020_matrix() -> Mat3 {
    primaries_to_bt2020_matrix(DISPLAY_P3_PRIMARIES)
}

/// Computes the pre-composed SDR source primaries -> linear BT.2020 matrix including optional
/// [`SdrGamutMapping`] saturation expansion.
#[must_use]
pub fn sdr_gamut_to_bt2020_matrix(
    src: ColorPrimaries,
    mapping: SdrGamutMapping,
    expansion: f32,
) -> Mat3 {
    let accurate = primaries_to_bt2020_matrix(src);
    let t = if expansion.is_finite() {
        expansion.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let target = match mapping {
        SdrGamutMapping::AccurateRec709 => return accurate,
        SdrGamutMapping::ExpandedP3 => display_p3_to_bt2020_matrix(),
        SdrGamutMapping::VividBt2020 => identity_mat3(),
    };
    lerp_mat3(accurate, target, t)
}

/// Approximates the CIE 1931 xy chromaticity of a correlated color temperature (`1700..=6500 K`)
/// using the Kang/Kim Planckian locus approximation below 4000 K and the CIE D-illuminant locus at
/// or above 4000 K.
#[must_use]
pub fn kelvin_to_xy(kelvin: u32) -> ChromaticityXy {
    let t = f64::from(kelvin.clamp(1700, 6500));
    let inv_t = 1.0 / t;
    let x = if t < 4000.0 {
        -0.266_123_9e9 * inv_t.powi(3) - 0.234_358_9e6 * inv_t.powi(2)
            + 0.877_695_6e3 * inv_t
            + 0.179_910
    } else {
        -3.025_846_9e9 * inv_t.powi(3)
            + 2.107_037_9e6 * inv_t.powi(2)
            + 0.222_634_7e3 * inv_t
            + 0.240_390
    };
    let y = if t < 2222.0 {
        -1.106_381_4 * x.powi(3) - 1.348_110_20 * x.powi(2) + 2.185_558_32 * x - 0.202_196_83
    } else if t < 4000.0 {
        -0.954_947_6 * x.powi(3) - 1.374_185_93 * x.powi(2) + 2.091_370_15 * x - 0.167_488_67
    } else {
        3.081_758_0 * x.powi(3) - 5.873_386_70 * x.powi(2) + 3.751_129_97 * x - 0.370_014_83
    };
    ChromaticityXy {
        x: x as f32,
        y: y as f32,
    }
}

/// Computes the white-normalized (`max row sum <= 1.0`) Bradford D65 -> `kelvin` Night Light matrix
/// in linear BT.2020 space. Returns exact identity at `kelvin >= 6500`.
#[must_use]
pub fn night_light_bt2020_matrix(kelvin: u32) -> Mat3 {
    if kelvin >= 6500 {
        return identity_mat3();
    }
    let bt2020_to_xyz = primaries_to_xyz_matrix(BT2020_PRIMARIES);
    let Some(xyz_to_bt2020) = invert_mat3(bt2020_to_xyz) else {
        return identity_mat3();
    };
    let adapt = bradford_adapt_xyz_matrix(xy_to_xyz(D65_WHITE), xy_to_xyz(kelvin_to_xy(kelvin)));
    let mut matrix = mul_mat3(xyz_to_bt2020, mul_mat3(adapt, bt2020_to_xyz));
    let max_row_sum = matrix
        .iter()
        .map(|row| row[0] + row[1] + row[2])
        .fold(0.0_f32, f32::max);
    if max_row_sum > 1.0 && max_row_sum.is_finite() {
        let scale = 1.0 / max_row_sum;
        for row in &mut matrix {
            for elem in row {
                *elem *= scale;
            }
        }
    }
    matrix
}

/// SMPTE ST 2084 PQ Inverse EOTF (linear normalized `L / 10000.0` -> PQ) without upper clamp so
/// BT.2390-10 handles super-10,000-nit values cleanly. Negative or NaN inputs map to `0.0`.
#[must_use]
pub fn linear_to_pq_unclamped(l_norm: f32) -> f32 {
    if !l_norm.is_finite() || l_norm <= 0.0 {
        return 0.0;
    }
    let y = f64::from(l_norm).powf(PQ_M1);
    let num = PQ_C1 + PQ_C2 * y;
    let den = 1.0 + PQ_C3 * y;
    (num / den).powf(PQ_M2) as f32
}

/// SMPTE ST 2084 PQ Inverse EOTF clamped strictly into `[0.0, 1.0]`.
#[must_use]
pub fn linear_to_pq(l_norm: f32) -> f32 {
    linear_to_pq_unclamped(l_norm.clamp(0.0, 1.0)).clamp(0.0, 1.0)
}

/// SMPTE ST 2084 PQ EOTF (PQ code in `[0.0, 1.0]` -> linear normalized `L / 10000.0`).
#[must_use]
pub fn pq_to_linear(pq: f32) -> f32 {
    if !pq.is_finite() || pq <= 0.0 {
        return 0.0;
    }
    let e = f64::from(pq.clamp(0.0, 1.0)).powf(1.0 / PQ_M2);
    let num = (e - PQ_C1).max(0.0);
    let den = (PQ_C2 - PQ_C3 * e).max(1e-12);
    (num / den).powf(1.0 / PQ_M1) as f32
}

/// True-black-anchored ITU-R BT.2390-10 EETF with `m0`-clamped C¹ monotone Hermite spline.
///
/// Bypasses cleanly whenever `source_max_nits <= target_peak_nits`.
#[must_use]
pub fn bt2390_eetf_nits(l_nits: f32, source_max_nits: f32, target_peak_nits: f32) -> f32 {
    bt2390_eetf_nits_with_black(
        l_nits,
        Bt2390Range {
            source: LuminanceRange {
                min_nits: 0.0,
                max_nits: source_max_nits,
            },
            target: LuminanceRange {
                min_nits: 0.0,
                max_nits: target_peak_nits,
            },
        },
    )
}

fn sanitize_luminance_range(range: LuminanceRange) -> LuminanceRange {
    let clamp_nonneg = |v: f32| if v.is_finite() { v.max(0.0) } else { 0.0 };
    LuminanceRange {
        min_nits: clamp_nonneg(range.min_nits),
        max_nits: clamp_nonneg(range.max_nits),
    }
}

fn bt2390_params(range: Bt2390Range) -> Bt2390Params {
    let e_lb = linear_to_pq_unclamped(range.source.min_nits / PQ_MAX_NITS);
    let e_lw = linear_to_pq_unclamped(range.source.max_nits / PQ_MAX_NITS).max(e_lb + 1e-5);
    let span = e_lw - e_lb;
    let e_min = linear_to_pq_unclamped(range.target.min_nits / PQ_MAX_NITS);
    let e_max = linear_to_pq_unclamped(
        range.target.max_nits.max(range.target.min_nits + 1e-3) / PQ_MAX_NITS,
    );
    let min_lum = ((e_min - e_lb) / span).clamp(0.0, BT2390_MAX_MIN_LUM);
    let max_lum = ((e_max - e_lb) / span).clamp((min_lum + 0.05).max(0.05), 0.9999);
    Bt2390Params {
        e_lb,
        span,
        min_lum,
        max_lum,
    }
}

fn bt2390_curve_nits(l_nits: f32, p: &Bt2390Params) -> f32 {
    let e1 = ((linear_to_pq_unclamped(l_nits / PQ_MAX_NITS) - p.e_lb) / p.span).clamp(0.0, 1.0);
    let ks = (1.5 * p.max_lum - 0.5).max(0.0);
    let e2 = if e1 <= ks {
        e1
    } else {
        let m0 = (1.0 - ks).min(3.0 * (p.max_lum - ks));
        let t = (e1 - ks) / (1.0 - ks).max(1e-5);
        let t2 = t * t;
        let t3 = t2 * t;
        (2.0 * t3 - 3.0 * t2 + 1.0) * ks
            + (t3 - 2.0 * t2 + t) * m0
            + (-2.0 * t3 + 3.0 * t2) * p.max_lum
    };
    let d = 1.0 - e2;
    let d2 = d * d;
    let e3 = (e2 + p.min_lum * d2 * d2).clamp(0.0, 1.0);
    pq_to_linear(e3 * p.span + p.e_lb) * PQ_MAX_NITS
}

#[must_use]
pub fn bt2390_eetf_nits_with_black(l_nits: f32, range: Bt2390Range) -> f32 {
    if !l_nits.is_finite() {
        return 0.0;
    }
    let clean = Bt2390Range {
        source: sanitize_luminance_range(range.source),
        target: sanitize_luminance_range(range.target),
    };
    let has_black_floor = clean.target.min_nits > BT2390_BLACK_BYPASS_NITS
        || clean.source.min_nits > BT2390_BLACK_BYPASS_NITS;
    if l_nits <= BT2390_ZERO_INPUT_NITS {
        return if has_black_floor {
            let p = bt2390_params(clean);
            pq_to_linear(p.min_lum * p.span + p.e_lb) * PQ_MAX_NITS
        } else {
            0.0
        };
    }
    let no_peak_rolloff =
        clean.target.max_nits <= 0.0 || clean.source.max_nits <= clean.target.max_nits;
    if !has_black_floor && no_peak_rolloff {
        return l_nits;
    }
    let p = bt2390_params(clean);
    bt2390_curve_nits(l_nits, &p)
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "re-exported from hdr module on integration")
)]
#[must_use]
pub fn bt1886_k(range: LuminanceRange) -> f32 {
    if !range.min_nits.is_finite() || !range.max_nits.is_finite() {
        return 0.0;
    }
    let lb = range.min_nits.max(0.0);
    if lb <= 0.0 || range.max_nits <= lb + BT1886_MIN_SPAN_NITS {
        return 0.0;
    }
    (lb / range.max_nits)
        .powf(1.0 / BT1886_GAMMA)
        .clamp(0.0, 1.0 - f32::EPSILON)
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "re-exported from hdr module on integration")
)]
#[must_use]
pub fn decode_bt1886_scalar(v: f32, range: LuminanceRange) -> f32 {
    if !v.is_finite() {
        return 0.0;
    }
    let k = bt1886_k(range);
    ((1.0 - k) * v + k).max(0.0).powf(BT1886_GAMMA)
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "re-exported from hdr module on integration")
)]
#[must_use]
pub fn hlg_apply_black_lift_signal(e: f32, beta: f32) -> f32 {
    if !e.is_finite() {
        return 0.0;
    }
    let b = if beta.is_finite() {
        beta.clamp(0.0, 1.0)
    } else {
        0.0
    };
    ((1.0 - b) * e + b).max(0.0)
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "re-exported from hdr module on integration")
)]
#[must_use]
pub fn hlg_black_lift_beta(display: HlgDisplayRange) -> f32 {
    if !display.min_lum_nits.is_finite() || !display.peak_nits.is_finite() {
        return 0.0;
    }
    let lb = display.min_lum_nits.max(0.0);
    if lb <= 0.0 {
        return 0.0;
    }
    let lw = display.peak_nits.max(50.0);
    let gamma = 1.2 + 0.42 * (lw / 1000.0).log2() * core::f32::consts::LOG10_2;
    (3.0 * (lb / lw).powf(1.0 / gamma)).sqrt().clamp(0.0, 1.0)
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "re-exported from hdr module on integration")
)]
#[must_use]
pub fn hlg_ootf_nits_rgb(e_prime_rgb: [f32; 3], display: HlgDisplayRange) -> [f32; 3] {
    let lw = if display.peak_nits.is_finite() {
        display.peak_nits.max(50.0)
    } else {
        1000.0
    };
    let beta = hlg_black_lift_beta(display);
    let gamma = 1.2 + 0.42 * (lw / 1000.0).log2() * core::f32::consts::LOG10_2;
    let linear = e_prime_rgb.map(|c| {
        let lifted = hlg_apply_black_lift_signal(c, beta);
        if !lifted.is_finite() || lifted <= 0.0 {
            return 0.0;
        }
        let v = lifted.clamp(0.0, 1.0);
        if v <= 0.5 {
            (v * v) / 3.0
        } else {
            (((v - HLG_C) / HLG_A).exp() + HLG_B) / 12.0
        }
    });
    let ys = linear[0] * BT2020_LUMA[0] + linear[1] * BT2020_LUMA[1] + linear[2] * BT2020_LUMA[2];
    if ys <= 0.0 {
        return [0.0; 3];
    }
    let scale = lw * ys.powf(gamma - 1.0);
    linear.map(|c| c * scale)
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "re-exported from hdr module on integration")
)]
#[must_use]
pub fn bt2020_to_oklab(rgb_2020: [f32; 3]) -> Oklab {
    let xyz = mul_mat3_vec3(primaries_to_xyz_matrix(BT2020_PRIMARIES), rgb_2020);
    let lms = mul_mat3_vec3(OKLAB_M1, xyz);
    let lms_cbrt = lms.map(|x| {
        if x.is_finite() && x != 0.0 {
            x.cbrt()
        } else {
            0.0
        }
    });
    let lab = mul_mat3_vec3(OKLAB_M2, lms_cbrt);
    Oklab {
        l: lab[0],
        a: lab[1],
        b: lab[2],
    }
}

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "re-exported from hdr module on integration")
)]
#[must_use]
pub fn compress_bt2020_to_gamut(rgb_2020: [f32; 3], target: GamutCompressionTarget) -> [f32; 3] {
    let clean = rgb_2020.map(|c| if c.is_finite() { c } else { 0.0 });
    let max_rgb = clean[0].max(clean[1]).max(clean[2]);
    let scale = if target.unclipped_hdr_passthrough && max_rgb > 1.0 {
        max_rgb
    } else {
        1.0
    };
    let norm = clean.map(|c| c / scale);
    let dst = mul_mat3_vec3(target.bt2020_to_dst, norm);
    if dst.iter().all(|&c| (-1e-5..=1.0 + 1e-5).contains(&c)) {
        return dst.map(|c| c.clamp(0.0, 1.0) * scale);
    }
    let xyz_to_bt2020 =
        invert_mat3(primaries_to_xyz_matrix(BT2020_PRIMARIES)).unwrap_or_else(identity_mat3);
    let xyz_to_dst = mul_mat3(target.bt2020_to_dst, xyz_to_bt2020);
    let lab = bt2020_to_oklab(norm);
    let to_dst = |candidate: Oklab| {
        let lms_cbrt = mul_mat3_vec3(OKLAB_M2_INV, [candidate.l, candidate.a, candidate.b]);
        let lms = lms_cbrt.map(|c| c * c * c);
        mul_mat3_vec3(xyz_to_dst, mul_mat3_vec3(OKLAB_M1_INV, lms))
    };
    let chroma = (lab.a * lab.a + lab.b * lab.b).sqrt();
    let l0 = match target.intent {
        GamutMappingIntent::Relative => lab.l.clamp(0.0, 1.0),
        GamutMappingIntent::Perceptual => {
            let weight = (chroma * 0.5).clamp(0.0, 0.35);
            (lab.l + (0.5 - lab.l) * weight).clamp(0.0, 1.0)
        }
    };
    if chroma <= 1e-6 {
        let y = (l0 * l0 * l0).clamp(0.0, 1.0) * scale;
        return [y, y, y];
    }
    let mut lo = 0.0_f32;
    let mut hi = 1.0_f32;
    for _ in 0..12 {
        let mid = 0.5 * (lo + hi);
        let candidate = Oklab {
            l: l0 + (lab.l - l0) * mid,
            a: lab.a * mid,
            b: lab.b * mid,
        };
        if to_dst(candidate).iter().all(|&c| (0.0..=1.0).contains(&c)) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let mapped = Oklab {
        l: l0 + (lab.l - l0) * lo,
        a: lab.a * lo,
        b: lab.b * lo,
    };
    to_dst(mapped).map(|c| c.clamp(0.0, 1.0) * scale)
}

/// Decodes a single electrical SDR value into linear light using [`SdrEotfMode`].
#[must_use]
pub fn decode_sdr_eotf_scalar(value: f32, mode: SdrEotfMode) -> f32 {
    if !value.is_finite() {
        return 0.0;
    }
    match mode {
        SdrEotfMode::SrgbPiecewise => {
            let v = value.clamp(0.0, 1.0);
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        }
        SdrEotfMode::Gamma22 => value.clamp(0.0, 1.0).powf(2.2),
        SdrEotfMode::Gamma24 => value.clamp(0.0, 1.0).powf(2.4),
        SdrEotfMode::Custom { gamma } => {
            let g = if gamma.is_finite() {
                gamma.clamp(1.0, 10.0)
            } else {
                2.2
            };
            value.signum() * value.abs().powf(g)
        }
    }
}

/// Encodes a single linear light value into an electrical SDR code using the inverse of
/// [`SdrEotfMode`].
#[must_use]
pub fn encode_sdr_oetf_scalar(value: f32, mode: SdrEotfMode) -> f32 {
    if !value.is_finite() {
        return 0.0;
    }
    match mode {
        SdrEotfMode::SrgbPiecewise => {
            let v = value.clamp(0.0, 1.0);
            if v <= 0.003_130_8 {
                v * 12.92
            } else {
                1.055 * v.powf(1.0 / 2.4) - 0.055
            }
        }
        SdrEotfMode::Gamma22 => value.clamp(0.0, 1.0).powf(1.0 / 2.2),
        SdrEotfMode::Gamma24 => value.clamp(0.0, 1.0).powf(1.0 / 2.4),
        SdrEotfMode::Custom { gamma } => {
            let g = if gamma.is_finite() {
                gamma.clamp(1.0, 10.0)
            } else {
                2.2
            };
            value.signum() * value.abs().powf(1.0 / g)
        }
    }
}

/// Decodes an RGB triplet using [`decode_sdr_eotf_scalar`].
#[must_use]
pub fn decode_sdr_eotf_rgb(rgb: [f32; 3], mode: SdrEotfMode) -> [f32; 3] {
    [
        decode_sdr_eotf_scalar(rgb[0], mode),
        decode_sdr_eotf_scalar(rgb[1], mode),
        decode_sdr_eotf_scalar(rgb[2], mode),
    ]
}

/// Encodes an RGB triplet using [`encode_sdr_oetf_scalar`].
#[must_use]
pub fn encode_sdr_oetf_rgb(rgb: [f32; 3], mode: SdrEotfMode) -> [f32; 3] {
    [
        encode_sdr_oetf_scalar(rgb[0], mode),
        encode_sdr_oetf_scalar(rgb[1], mode),
        encode_sdr_oetf_scalar(rgb[2], mode),
    ]
}

fn lerp_mat3(a: Mat3, b: Mat3, t: f32) -> Mat3 {
    let mut out = [[0.0_f32; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            out[r][c] = a[r][c] + (b[r][c] - a[r][c]) * t;
        }
    }
    out
}

#[cfg(test)]
#[path = "color_tests.rs"]
mod color_tests;
