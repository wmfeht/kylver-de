// SPDX-License-Identifier: MIT

// Shared HDR colorimetry constants and pure WGSL helper functions prepended to
// `scene_hdr.wgsl`, `hdr_output.wgsl`, `capture_blit.wgsl`, and `capture_fused.wgsl`
// via `concat!(include_str!(...))`.

const PQ_MAX_NITS: f32 = 10000.0;
const PQ_M1: f32 = 2610.0 / 16384.0;
const PQ_M2: f32 = 2523.0 / 32.0;
const PQ_C1: f32 = 3424.0 / 4096.0;
const PQ_C2: f32 = 2413.0 / 128.0;
const PQ_C3: f32 = 2392.0 / 128.0;

const BT2020_LUMA: vec3<f32> = vec3<f32>(0.2627, 0.6780, 0.0593);
const BT2020_TO_REC709_R0: vec3<f32> = vec3<f32>(1.6604910, -0.5876411, -0.0728499);
const BT2020_TO_REC709_R1: vec3<f32> = vec3<f32>(-0.1245505, 1.1328999, -0.0083494);
const BT2020_TO_REC709_R2: vec3<f32> = vec3<f32>(-0.0181508, -0.1005789, 1.1187297);

const BT2020_TO_XYZ_R0: vec3<f32> = vec3<f32>(0.63695805, 0.14461690, 0.16888098);
const BT2020_TO_XYZ_R1: vec3<f32> = vec3<f32>(0.26270021, 0.67799807, 0.05930172);
const BT2020_TO_XYZ_R2: vec3<f32> = vec3<f32>(0.00000000, 0.02807269, 1.06098506);

const XYZ_TO_BT2020_R0: vec3<f32> = vec3<f32>(1.71665119, -0.35567078, -0.25336628);
const XYZ_TO_BT2020_R1: vec3<f32> = vec3<f32>(-0.66668435, 1.61648124, 0.01576855);
const XYZ_TO_BT2020_R2: vec3<f32> = vec3<f32>(0.01763986, -0.04277061, 0.94210312);

const OKLAB_M1_R0: vec3<f32> = vec3<f32>(0.818933, 0.36186675, -0.12885972);
const OKLAB_M1_R1: vec3<f32> = vec3<f32>(0.032984544, 0.9293119, 0.03614564);
const OKLAB_M1_R2: vec3<f32> = vec3<f32>(0.0482003, 0.26436627, 0.6338517);

const OKLAB_M1_INV_R0: vec3<f32> = vec3<f32>(1.2270138, -0.5578, 0.28125614);
const OKLAB_M1_INV_R1: vec3<f32> = vec3<f32>(-0.04058018, 1.1122569, -0.07167668);
const OKLAB_M1_INV_R2: vec3<f32> = vec3<f32>(-0.07638128, -0.42148197, 1.5861632);

const OKLAB_M2_R0: vec3<f32> = vec3<f32>(0.21045426, 0.7936178, -0.004072047);
const OKLAB_M2_R1: vec3<f32> = vec3<f32>(1.9779985, -2.4285922, 0.4505937);
const OKLAB_M2_R2: vec3<f32> = vec3<f32>(0.025904037, 0.78277177, -0.80867577);

const OKLAB_M2_INV_R0: vec3<f32> = vec3<f32>(0.99999999, 0.3963378, 0.21580376);
const OKLAB_M2_INV_R1: vec3<f32> = vec3<f32>(1.0, -0.10556134, -0.06385417);
const OKLAB_M2_INV_R2: vec3<f32> = vec3<f32>(1.0, -0.08948418, -1.2914855);

fn mul_row_mat3(r0: vec3<f32>, r1: vec3<f32>, r2: vec3<f32>, v: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(dot(r0, v), dot(r1, v), dot(r2, v));
}

fn safe_pow_f32(base: f32, exponent: f32) -> f32 {
    return select(0.0, pow(max(base, 1e-30), exponent), base > 0.0);
}

fn safe_pow_vec3(base: vec3<f32>, exponent: vec3<f32>) -> vec3<f32> {
    return select(
        vec3<f32>(0.0),
        pow(max(base, vec3<f32>(1e-30)), exponent),
        base > vec3<f32>(0.0),
    );
}

fn decode_srgb_piecewise_scalar(v_in: f32) -> f32 {
    let v = clamp(v_in, 0.0, 1.0);
    let low = v / 12.92;
    let high = safe_pow_f32((v + 0.055) / 1.055, 2.4);
    return select(high, low, v <= 0.04045);
}

fn encode_srgb_piecewise_scalar(v_in: f32) -> f32 {
    let v = clamp(v_in, 0.0, 1.0);
    let low = v * 12.92;
    let high = 1.055 * safe_pow_f32(v, 1.0 / 2.4) - 0.055;
    return select(high, low, v <= 0.0031308);
}

fn encode_sdr_oetf(rgb: vec3<f32>, mode: u32, power_gamma: f32) -> vec3<f32> {
    if (mode == 0u) {
        return vec3<f32>(
            encode_srgb_piecewise_scalar(rgb.r),
            encode_srgb_piecewise_scalar(rgb.g),
            encode_srgb_piecewise_scalar(rgb.b),
        );
    }
    if (mode == 1u) {
        return safe_pow_vec3(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1.0 / 2.2));
    }
    if (mode == 2u || mode == 4u) {
        return safe_pow_vec3(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1.0 / 2.4));
    }
    let g = clamp(power_gamma, 1.0, 10.0);
    return sign(rgb) * safe_pow_vec3(abs(rgb), vec3<f32>(1.0 / g));
}

fn linear_to_pq_unclamped(l_norm: f32) -> f32 {
    if (l_norm <= 0.0) {
        return 0.0;
    }
    let y = safe_pow_f32(l_norm, PQ_M1);
    return safe_pow_f32((PQ_C1 + PQ_C2 * y) / (1.0 + PQ_C3 * y), PQ_M2);
}

fn linear_to_pq_scalar(l_norm: f32) -> f32 {
    return clamp(linear_to_pq_unclamped(clamp(l_norm, 0.0, 1.0)), 0.0, 1.0);
}

fn linear_to_pq_vec3(rgb_norm: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        linear_to_pq_scalar(rgb_norm.r),
        linear_to_pq_scalar(rgb_norm.g),
        linear_to_pq_scalar(rgb_norm.b),
    );
}

fn pq_to_linear_scalar(pq_in: f32) -> f32 {
    let pq = clamp(pq_in, 0.0, 1.0);
    if (pq <= 0.0) {
        return 0.0;
    }
    let e = safe_pow_f32(pq, 1.0 / PQ_M2);
    let num = max(e - PQ_C1, 0.0);
    let den = max(PQ_C2 - PQ_C3 * e, 1e-6);
    return select(0.0, safe_pow_f32(num / den, 1.0 / PQ_M1), num > 0.0);
}

fn pq_to_linear_vec3(pq: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        pq_to_linear_scalar(pq.r),
        pq_to_linear_scalar(pq.g),
        pq_to_linear_scalar(pq.b),
    );
}

fn bt2390_eetf_rgb_with_black(
    rgb: vec3<f32>,
    source_min_nits: f32,
    source_max_nits: f32,
    target_min_nits: f32,
    target_max_nits: f32,
) -> vec3<f32> {
    let src_min = max(source_min_nits, 0.0);
    let src_max = max(source_max_nits, 0.0);
    let tgt_min = max(target_min_nits, 0.0);
    let tgt_max = max(target_max_nits, 0.0);
    let has_black_floor = tgt_min > 0.0005 || src_min > 0.0005;
    let no_peak_rolloff = tgt_max <= 0.0 || src_max <= tgt_max;
    if (!has_black_floor && no_peak_rolloff) {
        return rgb;
    }
    let e_lb = linear_to_pq_unclamped(src_min / PQ_MAX_NITS);
    let e_lw = max(linear_to_pq_unclamped(src_max / PQ_MAX_NITS), e_lb + 1e-5);
    let span = e_lw - e_lb;
    let e_min = linear_to_pq_unclamped(tgt_min / PQ_MAX_NITS);
    let e_max = linear_to_pq_unclamped(max(tgt_max, tgt_min + 1e-3) / PQ_MAX_NITS);
    // Cap minLum at 0.25 so dE3/dE2 = 1 - 4*minLum*(1 - E2)^3 stays non-negative.
    let min_lum = clamp((e_min - e_lb) / span, 0.0, 0.25);
    let max_lum = clamp((e_max - e_lb) / span, max(min_lum + 0.05, 0.05), 0.9999);
    let l_metric = max(rgb.r, max(rgb.g, rgb.b));
    if (l_metric <= 1e-6) {
        if (has_black_floor) {
            return vec3<f32>(pq_to_linear_scalar(min_lum * span + e_lb) * PQ_MAX_NITS);
        }
        return vec3<f32>(0.0);
    }
    let ks = max(1.5 * max_lum - 0.5, 0.0);
    let e = linear_to_pq_unclamped(l_metric / PQ_MAX_NITS);
    let e1 = clamp((e - e_lb) / span, 0.0, 1.0);
    var e2 = e1;
    if (e1 > ks) {
        let m0 = min(1.0 - ks, 3.0 * (max_lum - ks));
        let t = (e1 - ks) / max(1.0 - ks, 1e-5);
        let t2 = t * t;
        let t3 = t2 * t;
        e2 = (2.0 * t3 - 3.0 * t2 + 1.0) * ks
            + (t3 - 2.0 * t2 + t) * m0
            + (-2.0 * t3 + 3.0 * t2) * max_lum;
    }
    let d = 1.0 - e2;
    let d2 = d * d;
    let e3 = clamp(e2 + min_lum * d2 * d2, 0.0, 1.0);
    let l_out = pq_to_linear_scalar(e3 * span + e_lb) * PQ_MAX_NITS;
    return rgb * (l_out / l_metric);
}

fn bt2390_eetf_rgb(rgb: vec3<f32>, source_max_nits: f32, target_peak_nits: f32) -> vec3<f32> {
    return bt2390_eetf_rgb_with_black(rgb, 0.0, source_max_nits, 0.0, target_peak_nits);
}

fn signed_cbrt(x: f32) -> f32 {
    let ax = abs(x);
    return select(0.0, select(-1.0, 1.0, x >= 0.0) * pow(max(ax, 1e-30), 1.0 / 3.0), ax > 0.0);
}

fn bt2020_to_oklab(rgb_2020: vec3<f32>) -> vec3<f32> {
    let xyz = mul_row_mat3(BT2020_TO_XYZ_R0, BT2020_TO_XYZ_R1, BT2020_TO_XYZ_R2, rgb_2020);
    let lms = mul_row_mat3(OKLAB_M1_R0, OKLAB_M1_R1, OKLAB_M1_R2, xyz);
    let lms_cbrt = vec3<f32>(signed_cbrt(lms.x), signed_cbrt(lms.y), signed_cbrt(lms.z));
    return mul_row_mat3(OKLAB_M2_R0, OKLAB_M2_R1, OKLAB_M2_R2, lms_cbrt);
}

fn oklab_to_bt2020(lab: vec3<f32>) -> vec3<f32> {
    let lms_cbrt = mul_row_mat3(OKLAB_M2_INV_R0, OKLAB_M2_INV_R1, OKLAB_M2_INV_R2, lab);
    let lms = lms_cbrt * lms_cbrt * lms_cbrt;
    let xyz = mul_row_mat3(OKLAB_M1_INV_R0, OKLAB_M1_INV_R1, OKLAB_M1_INV_R2, lms);
    return mul_row_mat3(XYZ_TO_BT2020_R0, XYZ_TO_BT2020_R1, XYZ_TO_BT2020_R2, xyz);
}

fn compress_bt2020_to_gamut(
    rgb_2020: vec3<f32>,
    r0: vec3<f32>,
    r1: vec3<f32>,
    r2: vec3<f32>,
    is_relative: bool,
    unclipped_hdr: bool,
) -> vec3<f32> {
    let max_rgb = max(rgb_2020.r, max(rgb_2020.g, rgb_2020.b));
    let scale = select(1.0, max_rgb, unclipped_hdr && max_rgb > 1.0);
    let norm = rgb_2020 / scale;
    let dst = mul_row_mat3(r0, r1, r2, norm);
    let min_d = min(dst.r, min(dst.g, dst.b));
    let max_d = max(dst.r, max(dst.g, dst.b));
    if (min_d >= -1e-5 && max_d <= 1.0 + 1e-5) {
        return clamp(dst, vec3<f32>(0.0), vec3<f32>(1.0)) * scale;
    }
    let lab = bt2020_to_oklab(norm);
    let chroma = length(lab.yz);
    let perceptual_w = clamp(chroma * 0.5, 0.0, 0.35);
    let l0 = select(
        clamp(mix(lab.x, 0.5, perceptual_w), 0.0, 1.0),
        clamp(lab.x, 0.0, 1.0),
        is_relative,
    );
    if (chroma <= 1e-6) {
        let y = clamp(l0 * l0 * l0, 0.0, 1.0) * scale;
        return vec3<f32>(y);
    }
    var lo = 0.0;
    var hi = 1.0;
    for (var i = 0u; i < 12u; i = i + 1u) {
        let mid = 0.5 * (lo + hi);
        let cand_lab = vec3<f32>(mix(l0, lab.x, mid), lab.y * mid, lab.z * mid);
        let cand_dst = mul_row_mat3(r0, r1, r2, oklab_to_bt2020(cand_lab));
        let in_gamut = min(cand_dst.r, min(cand_dst.g, cand_dst.b)) >= 0.0
            && max(cand_dst.r, max(cand_dst.g, cand_dst.b)) <= 1.0;
        lo = select(lo, mid, in_gamut);
        hi = select(mid, hi, in_gamut);
    }
    let mapped_lab = vec3<f32>(mix(l0, lab.x, lo), lab.y * lo, lab.z * lo);
    let mapped_dst = mul_row_mat3(r0, r1, r2, oklab_to_bt2020(mapped_lab));
    return clamp(mapped_dst, vec3<f32>(0.0), vec3<f32>(1.0)) * scale;
}

fn bt2020_to_rec709_clamped(rgb_2020: vec3<f32>) -> vec3<f32> {
    return compress_bt2020_to_gamut(
        rgb_2020,
        BT2020_TO_REC709_R0,
        BT2020_TO_REC709_R1,
        BT2020_TO_REC709_R2,
        false,
        false,
    );
}

fn pcg_hash(v_in: u32) -> u32 {
    let state = v_in * 747796405u + 2891336453u;
    let word = ((state >> ((state >> 28u) + 4u)) ^ state) * 277803737u;
    return (word >> 22u) ^ word;
}

fn spatial_tpdf(frag_xy: vec2<f32>) -> f32 {
    let px = vec2<u32>(u32(max(floor(frag_xy.x), 0.0)), u32(max(floor(frag_xy.y), 0.0)));
    let seed = px.x * 1664525u + px.y * 1013904223u + 0x9e3779b9u;
    let n1 = f32(pcg_hash(seed) & 0x00ffffffu) / f32(0x01000000u);
    let n2 = f32(pcg_hash(seed ^ 0x85ebca6bu) & 0x00ffffffu) / f32(0x01000000u);
    return n1 - n2;
}
