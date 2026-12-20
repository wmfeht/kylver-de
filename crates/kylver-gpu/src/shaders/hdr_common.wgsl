// SPDX-License-Identifier: MIT

// Shared HDR colorimetry constants and pure WGSL helper functions prepended to
// `scene_hdr.wgsl`, `hdr_output.wgsl`, and `capture_blit.wgsl` via `concat!(include_str!(...))`.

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
    if (mode == 2u) {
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

fn bt2390_eetf_rgb(rgb: vec3<f32>, source_max_nits: f32, target_peak_nits: f32) -> vec3<f32> {
    if (source_max_nits <= target_peak_nits || target_peak_nits <= 0.0) {
        return rgb;
    }
    let l_metric = max(rgb.r, max(rgb.g, rgb.b));
    if (l_metric <= 1e-6) {
        return vec3<f32>(0.0);
    }
    let lw = max(linear_to_pq_unclamped(source_max_nits / PQ_MAX_NITS), 1e-5);
    let lmax = linear_to_pq_unclamped(target_peak_nits / PQ_MAX_NITS);
    let max_lum = clamp(lmax / lw, 0.05, 0.9999);
    let ks = max(1.5 * max_lum - 0.5, 0.0);
    let m0 = min(1.0 - ks, 3.0 * (max_lum - ks));
    let e = linear_to_pq_unclamped(l_metric / PQ_MAX_NITS);
    let e1 = clamp(e / lw, 0.0, 1.0);
    var e2 = e1;
    if (e1 > ks) {
        let t = (e1 - ks) / max(1.0 - ks, 1e-5);
        let t2 = t * t;
        let t3 = t2 * t;
        e2 = (2.0 * t3 - 3.0 * t2 + 1.0) * ks
            + (t3 - 2.0 * t2 + t) * m0
            + (-2.0 * t3 + 3.0 * t2) * max_lum;
    }
    let l_out = pq_to_linear_scalar(e2 * lw) * PQ_MAX_NITS;
    return rgb * (l_out / l_metric);
}

fn bt2020_to_rec709_clamped(rgb_2020: vec3<f32>) -> vec3<f32> {
    let y = clamp(dot(rgb_2020, BT2020_LUMA), 0.0, 1.0);
    var lin = mul_row_mat3(
        BT2020_TO_REC709_R0,
        BT2020_TO_REC709_R1,
        BT2020_TO_REC709_R2,
        rgb_2020,
    );
    let min_c = min(lin.r, min(lin.g, lin.b));
    if (min_c < 0.0 && y > min_c + 1e-6) {
        let t = clamp(y / (y - min_c), 0.0, 1.0);
        lin = mix(vec3<f32>(y), lin, t);
    }
    let max_c = max(lin.r, max(lin.g, lin.b));
    if (max_c > 1.0) {
        if (y < 1.0 && max_c > y + 1e-6) {
            let t = clamp((1.0 - y) / (max_c - y), 0.0, 1.0);
            lin = mix(vec3<f32>(y), lin, t);
        } else {
            lin = lin / max_c;
        }
    }
    return clamp(lin, vec3<f32>(0.0), vec3<f32>(1.0));
}
