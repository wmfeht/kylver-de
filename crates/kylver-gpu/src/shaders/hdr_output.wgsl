// Final HDR output encode pass (`hdr_output.wgsl`).
//
// Consumes linear optical BT.2020 nits (`Rgba16Float`, `1.0 = 1.0 cd/m²`) and encodes to:
// - mode 0 (`HdrPqScanout`): dimmer -> linear Night Light -> [0, effective_peak_nits] -> ST 2084 PQ
//   + black-safe purely spatial `(frag_pos.xy)` 10-bit TPDF dither + optional R/B swap (`XR30`/`AR30`).
// - mode 1 (`HdrLinearBt2020`): linear passthrough with mirror letterbox & transform.
// - mode 2 (`SdrSrgb`): scene-peak BT.2390 -> / capture_sdr_white_nits -> BT.2020->Rec.709 gamut
//   clamp -> inverse-matched `encode_sdr_oetf` (+ `*Srgb` hardware target compensation).

const ENCODE_MODE_HDR_PQ: u32 = 0u;
const ENCODE_MODE_HDR_LINEAR: u32 = 1u;
const ENCODE_MODE_SDR_SRGB: u32 = 2u;

const FLAG_TARGET_IS_SRGB: u32 = 1u;
const FLAG_SWAP_RB: u32 = 2u;
const FLAG_HAS_LETTERBOX: u32 = 4u;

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

struct HdrOutputUniforms {
    night_light_row0: vec4<f32>,
    night_light_row1: vec4<f32>,
    night_light_row2: vec4<f32>,
    dst_rect: vec4<f32>,
    output_and_scale: vec4<f32>,
    sdr_and_dither: vec4<f32>,
    params_u: vec4<u32>,
};

@group(0) @binding(0)
var<uniform> u: HdrOutputUniforms;

@group(1) @binding(0)
var scene_tex: texture_2d<f32>;

@group(1) @binding(1)
var linear_sampler: sampler;

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    return vec4<f32>(positions[vid], 0.0, 1.0);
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

// Inverse mapping matching `OutputNdcBasis::for_output` across all 8 `wl_output::Transform` modes.
fn inverse_output_transform_uv(uv: vec2<f32>, transform: u32) -> vec2<f32> {
    if (transform == 1u) {
        return vec2<f32>(1.0 - uv.y, uv.x);
    }
    if (transform == 2u) {
        return vec2<f32>(1.0 - uv.x, 1.0 - uv.y);
    }
    if (transform == 3u) {
        return vec2<f32>(uv.y, 1.0 - uv.x);
    }
    if (transform == 4u) {
        return vec2<f32>(1.0 - uv.x, uv.y);
    }
    if (transform == 5u) {
        return vec2<f32>(uv.y, uv.x);
    }
    if (transform == 6u) {
        return vec2<f32>(uv.x, 1.0 - uv.y);
    }
    if (transform == 7u) {
        return vec2<f32>(1.0 - uv.y, 1.0 - uv.x);
    }
    return uv;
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

@fragment
fn fs_main(@builtin(position) frag_pos: vec4<f32>) -> @location(0) vec4<f32> {
    let flags = u.params_u.y;
    let has_letterbox = (flags & FLAG_HAS_LETTERBOX) != 0u;
    let dst_origin = u.dst_rect.xy;
    let dst_size = max(u.dst_rect.zw, vec2<f32>(1.0, 1.0));
    let local_uv = (frag_pos.xy - dst_origin) / dst_size;
    let inside = !has_letterbox
        || (frag_pos.x >= dst_origin.x
            && frag_pos.y >= dst_origin.y
            && frag_pos.x < dst_origin.x + dst_size.x
            && frag_pos.y < dst_origin.y + dst_size.y);

    let transform = select(0u, u.params_u.w, has_letterbox);
    let src_uv = clamp(inverse_output_transform_uv(local_uv, transform), vec2<f32>(0.0), vec2<f32>(1.0));
    // Sample unconditionally with explicit LOD 0.0 for naga uniformity validation.
    let sampled = textureSampleLevel(scene_tex, linear_sampler, src_uv, 0.0);

    let bits = bitcast<vec4<u32>>(sampled);
    let non_finite = (bits & vec4<u32>(0x7f800000u)) == vec4<u32>(0x7f800000u);
    let clean = select(sampled, vec4<f32>(0.0), non_finite);

    // Step 2: global software HDR dimmer (0.25..=1.00).
    let dimmer = clamp(u.output_and_scale.z, 0.25, 1.0);
    var l_nits = max(clean.rgb, vec3<f32>(0.0)) * dimmer;

    // Step 3: white-normalized linear BT.2020 Night Light matrix (no [0, 1] clamp).
    l_nits = max(
        mul_row_mat3(
            u.night_light_row0.xyz,
            u.night_light_row1.xyz,
            u.night_light_row2.xyz,
            l_nits,
        ),
        vec3<f32>(0.0),
    );

    // Step 4: output ceiling clamp preserving true black strictly at 0.0.
    let effective_peak = max(u.output_and_scale.w, 1.0);
    l_nits = clamp(l_nits, vec3<f32>(0.0), vec3<f32>(effective_peak));

    let mode = u.params_u.x;
    var out_color = vec4<f32>(l_nits, clamp(clean.a, 0.0, 1.0));

    if (mode == ENCODE_MODE_HDR_PQ) {
        var pq = linear_to_pq_vec3(clamp(l_nits, vec3<f32>(0.0), vec3<f32>(PQ_MAX_NITS)) / PQ_MAX_NITS);
        let dither_scale = u.sdr_and_dither.w;
        if (dither_scale > 0.0) {
            let dithered = clamp(pq + vec3<f32>(spatial_tpdf(frag_pos.xy) * dither_scale), vec3<f32>(0.0), vec3<f32>(1.0));
            pq = select(dithered, pq, (pq <= vec3<f32>(0.0)) | (pq >= vec3<f32>(1.0)));
        }
        if ((flags & FLAG_SWAP_RB) != 0u) {
            pq = pq.bgr;
        }
        out_color = vec4<f32>(pq, 1.0);
    } else if (mode == ENCODE_MODE_SDR_SRGB) {
        let sdr_white = max(u.sdr_and_dither.x, 1.0);
        let source_max = max(u.sdr_and_dither.y, 0.0);
        let mapped = bt2390_eetf_rgb(l_nits, source_max, sdr_white);
        let lin_709 = bt2020_to_rec709_clamped(mapped / sdr_white);
        let oetf_mode = u.params_u.z;
        let oetf_gamma = u.sdr_and_dither.z;
        var out_rgb = encode_sdr_oetf(lin_709, oetf_mode, oetf_gamma);
        if ((flags & FLAG_TARGET_IS_SRGB) != 0u) {
            if (oetf_mode == 0u) {
                out_rgb = lin_709;
            } else {
                out_rgb = vec3<f32>(
                    decode_srgb_piecewise_scalar(out_rgb.r),
                    decode_srgb_piecewise_scalar(out_rgb.g),
                    decode_srgb_piecewise_scalar(out_rgb.b),
                );
            }
        }
        out_color = vec4<f32>(clamp(out_rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
    }

    return select(vec4<f32>(0.0, 0.0, 0.0, 1.0), out_color, inside);
}
