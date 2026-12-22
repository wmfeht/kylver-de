// SPDX-License-Identifier: MIT

use super::color::{
    BT2020_PRIMARIES, Mat3, identity_mat3, invert_mat3, mul_mat3, mul_mat3_vec3,
    primaries_to_xyz_matrix,
};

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

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Oklab {
    pub l: f32,
    pub a: f32,
    pub b: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GamutMappingIntent {
    Perceptual,
    Relative,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GamutCompressionTarget {
    pub bt2020_to_dst: Mat3,
    pub intent: GamutMappingIntent,
    pub unclipped_hdr_passthrough: bool,
}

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
