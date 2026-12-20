// Zero-copy GPU-to-DMA-BUF capture blit shader.
//
// Copies a validated pixel crop rectangle from a composited 2D scene texture into a
// destination capture render target in a single fullscreen pass, supporting optional
// red/blue channel swizzle, opaque alpha forcing (for XRGB8888 / XBGR8888 / XB30 / XB4H),
// linear-to-sRGB encoding for *Srgb -> *Unorm SDR blits, HDR -> SDR BT.2390 tone mapping with
// inverse-matched SDR OETF, and HDR -> ST 2084 PQ10 encoding.

const FLAG_SWAP_RB: u32 = 1u;
const FLAG_FORCE_OPAQUE: u32 = 2u;
const FLAG_ENCODE_SRGB: u32 = 4u;
const FLAG_HDR_TO_SDR_TONEMAP: u32 = 8u;
const FLAG_HDR_TO_PQ10: u32 = 16u;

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

struct CaptureBlitUniforms {
    crop_origin: vec2<u32>,
    src_size: vec2<u32>,
    flags: u32,
    sdr_oetf_mode: u32,
    _pad0: u32,
    _pad1: u32,
    // `[sdr_white_nits, source_max_nits, sdr_oetf_gamma, 0.0]`.
    hdr_params: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u: CaptureBlitUniforms;

@group(0) @binding(1)
var src_tex: texture_2d<f32>;

@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vertex_index & 1u) << 2u) - 1.0;
    let y = f32((vertex_index & 2u) << 1u) - 1.0;
    return vec4<f32>(x, y, 0.0, 1.0);
}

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

fn linear_channel_to_srgb(c: f32) -> f32 {
    let clamped = clamp(c, 0.0, 1.0);
    let low = clamped * 12.92;
    let high = 1.055 * safe_pow_f32(clamped, 1.0 / 2.4) - 0.055;
    return select(high, low, clamped <= 0.0031308);
}

fn encode_sdr_oetf(rgb: vec3<f32>, mode: u32, power_gamma: f32) -> vec3<f32> {
    if (mode == 0u) {
        return vec3<f32>(
            linear_channel_to_srgb(rgb.r),
            linear_channel_to_srgb(rgb.g),
            linear_channel_to_srgb(rgb.b),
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

@fragment
fn fs_main(@builtin(position) frag_pos: vec4<f32>) -> @location(0) vec4<f32> {
    let max_coord = vec2<u32>(
        max(u.src_size.x, 1u) - 1u,
        max(u.src_size.y, 1u) - 1u,
    );
    let dst_px = vec2<u32>(u32(max(frag_pos.x, 0.0)), u32(max(frag_pos.y, 0.0)));
    let src_px = min(u.crop_origin + dst_px, max_coord);
    var color = textureLoad(src_tex, vec2<i32>(src_px), 0);

    if ((u.flags & (FLAG_HDR_TO_SDR_TONEMAP | FLAG_HDR_TO_PQ10)) != 0u) {
        let bits = bitcast<vec4<u32>>(color);
        let non_finite = (bits & vec4<u32>(0x7f800000u)) == vec4<u32>(0x7f800000u);
        color = select(color, vec4<f32>(0.0), non_finite);
        let a = clamp(color.a, 0.0, 1.0);
        var straight = select(color.rgb, select(vec3<f32>(0.0), color.rgb / max(a, 1e-5), a > 1e-5), a < 1.0);
        straight = max(straight, vec3<f32>(0.0));

        if ((u.flags & FLAG_HDR_TO_SDR_TONEMAP) != 0u) {
            let sdr_white = max(u.hdr_params.x, 1.0);
            let source_max = max(u.hdr_params.y, 0.0);
            let mapped = bt2390_eetf_rgb(straight, source_max, sdr_white);
            let lin_709 = bt2020_to_rec709_clamped(mapped / sdr_white);
            let encoded = encode_sdr_oetf(lin_709, u.sdr_oetf_mode, u.hdr_params.z);
            color = vec4<f32>(clamp(encoded, vec3<f32>(0.0), vec3<f32>(1.0)) * a, a);
        } else {
            let pq = linear_to_pq_vec3(clamp(straight, vec3<f32>(0.0), vec3<f32>(PQ_MAX_NITS)) / PQ_MAX_NITS);
            color = vec4<f32>(pq * a, a);
        }
    } else if ((u.flags & FLAG_ENCODE_SRGB) != 0u) {
        color = vec4<f32>(
            linear_channel_to_srgb(color.r),
            linear_channel_to_srgb(color.g),
            linear_channel_to_srgb(color.b),
            color.a,
        );
    }

    if ((u.flags & FLAG_SWAP_RB) != 0u) {
        color = vec4<f32>(color.b, color.g, color.r, color.a);
    }
    if ((u.flags & FLAG_FORCE_OPAQUE) != 0u) {
        color.a = 1.0;
    }
    return color;
}
