// Linear optical BT.2020 HDR + color-managed SDR scene compositor shader (`scene_hdr.wgsl`).
//
// Shares the exact 256-byte dynamic-offset uniform binding (`@group(0) @binding(0)`) with
// `scene.wgsl` (128B `QuadUniforms` + 128B `QuadColorUniforms`).
// Every 4-float uniform field is declared as `vec4<f32>` (never 4-element float arrays) and
// every 3x3 matrix uses explicit row dot products via `mul_row_mat3`.

const FLAG_SOLID_COLOR: u32 = 1u;
const FLAG_FORCE_OPAQUE: u32 = 2u;
const FLAG_SWAP_RB: u32 = 4u;
const FLAG_TEXTURE_IS_STRAIGHT_ALPHA: u32 = 8u;
const FLAG_CLIP_RECT: u32 = 16u;

const INPUT_KIND_SDR: u32 = 0u;
const INPUT_KIND_PQ: u32 = 1u;
const INPUT_KIND_HLG: u32 = 2u;
const INPUT_KIND_EXT_LINEAR: u32 = 3u;
const INPUT_KIND_DESKTOP_CHROME_SDR: u32 = 4u;
const INPUT_KIND_LINEAR_BT2020_PASSTHROUGH: u32 = 5u;

const COLOR_FLAG_LIMITED_RANGE: u32 = 4u;
const COLOR_FLAG_OUTPUT_IS_SDR: u32 = 8u;
const COLOR_FLAG_TARGET_IS_SRGB_FORMAT: u32 = 16u;
const COLOR_FLAG_HDR_PASSTHROUGH_UNCLIPPED: u32 = 32u;

const PQ_MAX_NITS: f32 = 10000.0;
const PQ_M1: f32 = 2610.0 / 16384.0;
const PQ_M2: f32 = 2523.0 / 32.0;
const PQ_C1: f32 = 3424.0 / 4096.0;
const PQ_C2: f32 = 2413.0 / 128.0;
const PQ_C3: f32 = 2392.0 / 128.0;

const HLG_A: f32 = 0.17883277;
const HLG_B: f32 = 0.28466892;
const HLG_C: f32 = 0.55991073;

const BT2020_LUMA: vec3<f32> = vec3<f32>(0.2627, 0.6780, 0.0593);
const BT2020_TO_REC709_R0: vec3<f32> = vec3<f32>(1.6604910, -0.5876411, -0.0728499);
const BT2020_TO_REC709_R1: vec3<f32> = vec3<f32>(-0.1245505, 1.1328999, -0.0083494);
const BT2020_TO_REC709_R2: vec3<f32> = vec3<f32>(-0.0181508, -0.1005789, 1.1187297);

struct QuadUniforms {
    ndc_x_axis: vec2<f32>,
    ndc_y_axis: vec2<f32>,
    ndc_origin: vec2<f32>,
    rect_origin: vec2<f32>,
    rect_size: vec2<f32>,
    anchor_px: vec2<f32>,
    scale: f32,
    rotation: f32,
    corner_radius_px: f32,
    opacity: f32,
    uv_origin: vec2<f32>,
    uv_size: vec2<f32>,
    solid_color: vec4<f32>,
    output_scale: f32,
    flags: u32,
    clip_corner_radius_px: f32,
    _pad0: u32,
    clip_rect: vec4<f32>,
};

struct QuadColorUniforms {
    input_kind: u32,
    sdr_eotf_mode: u32,
    tone_map_mode: u32,
    color_flags: u32,
    params_a: vec4<f32>,
    params_b: vec4<f32>,
    primaries_row0: vec4<f32>,
    primaries_row1: vec4<f32>,
    primaries_row2: vec4<f32>,
    params_c: vec4<f32>,
    _pad_color: vec4<f32>,
};

struct HdrQuadUniforms {
    quad: QuadUniforms,
    color: QuadColorUniforms,
};

@group(0) @binding(0)
var<uniform> u: HdrQuadUniforms;

@group(1) @binding(0)
var src_tex: texture_2d<f32>;

@group(1) @binding(1)
var src_sampler: sampler;

struct VertexOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) local_pos: vec2<f32>,
    @location(1) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> VertexOut {
    let unit = vec2<f32>(
        f32(vertex_index & 1u),
        f32((vertex_index >> 1u) & 1u),
    );
    let q = u.quad;
    let local_pos = unit * q.rect_size;
    let rel = (local_pos - q.anchor_px) * q.scale;
    let cs = cos(q.rotation);
    let sn = sin(q.rotation);
    let rotated = vec2<f32>(rel.x * cs - rel.y * sn, rel.x * sn + rel.y * cs);
    let logical_pos = q.rect_origin + q.anchor_px + rotated;
    let ndc = q.ndc_origin + logical_pos.x * q.ndc_x_axis + logical_pos.y * q.ndc_y_axis;

    var out: VertexOut;
    out.clip_pos = vec4<f32>(ndc, 0.0, 1.0);
    out.local_pos = local_pos;
    out.uv = q.uv_origin + unit * q.uv_size;
    return out;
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

fn decode_sdr_eotf(rgb: vec3<f32>, mode: u32, power_gamma: f32) -> vec3<f32> {
    if (mode == 0u) {
        return vec3<f32>(
            decode_srgb_piecewise_scalar(rgb.r),
            decode_srgb_piecewise_scalar(rgb.g),
            decode_srgb_piecewise_scalar(rgb.b),
        );
    }
    if (mode == 1u) {
        return safe_pow_vec3(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(2.2));
    }
    if (mode == 2u) {
        return safe_pow_vec3(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(2.4));
    }
    let g = clamp(power_gamma, 1.0, 10.0);
    return sign(rgb) * safe_pow_vec3(abs(rgb), vec3<f32>(g));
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

fn hlg_inverse_oetf_scalar(e_in: f32) -> f32 {
    let e = clamp(e_in, 0.0, 1.0);
    let low = (e * e) / 3.0;
    let high = (exp((e - HLG_C) / HLG_A) + HLG_B) / 12.0;
    return select(high, low, e <= 0.5);
}

fn hlg_inverse_oetf_vec3(rgb: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        hlg_inverse_oetf_scalar(rgb.r),
        hlg_inverse_oetf_scalar(rgb.g),
        hlg_inverse_oetf_scalar(rgb.b),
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

fn sd_rounded_box(p: vec2<f32>, half_size: vec2<f32>, radius: f32) -> f32 {
    let q = abs(p) - half_size + vec2<f32>(radius, radius);
    return length(max(q, vec2<f32>(0.0, 0.0))) + min(max(q.x, q.y), 0.0) - radius;
}

fn compute_coverage(local_pos: vec2<f32>) -> f32 {
    let q = u.quad;
    let px_scale = max(q.scale * q.output_scale, 0.0001);
    var coverage = 1.0;
    let max_r = 0.5 * min(q.rect_size.x, q.rect_size.y);
    let r = clamp(q.corner_radius_px, 0.0, max_r);
    if (r > 0.0) {
        let half_size = 0.5 * q.rect_size;
        let d_local = sd_rounded_box(local_pos - half_size, half_size, r);
        coverage = 1.0 - smoothstep(-0.5, 0.5, d_local * px_scale);
    }
    if ((q.flags & FLAG_CLIP_RECT) != 0u) {
        let clip_size = max(q.clip_rect.zw, vec2<f32>(0.0, 0.0));
        let clip_half = 0.5 * clip_size;
        let clip_center = q.clip_rect.xy + clip_half;
        let clip_r = clamp(q.clip_corner_radius_px, 0.0, 0.5 * min(clip_size.x, clip_size.y));
        let d_clip = sd_rounded_box(local_pos - clip_center, clip_half, clip_r);
        let clip_coverage = 1.0 - smoothstep(-0.5, 0.5, d_clip * px_scale);
        coverage = min(coverage, clip_coverage);
    }
    return coverage;
}

fn map_path_a_linear(rgb_in: vec3<f32>, c: QuadColorUniforms) -> vec3<f32> {
    var rgb = max(
        mul_row_mat3(c.primaries_row0.xyz, c.primaries_row1.xyz, c.primaries_row2.xyz, rgb_in),
        vec3<f32>(0.0),
    );
    var y_2020 = clamp(dot(rgb, BT2020_LUMA), 0.0, 1.0);
    let contrast = c.params_a.z;
    if (c.input_kind == INPUT_KIND_SDR && contrast != 1.0 && y_2020 > 1e-6) {
        let p = 0.18;
        let y_adj = select(
            1.0 - (1.0 - p) * safe_pow_f32((1.0 - y_2020) / (1.0 - p), contrast),
            p * safe_pow_f32(y_2020 / p, contrast),
            y_2020 <= p,
        );
        rgb = clamp(rgb * (y_adj / y_2020), vec3<f32>(0.0), vec3<f32>(1.0));
        y_2020 = y_adj;
    }
    if (c.params_a.w != 1.0) {
        rgb = max(mix(vec3<f32>(y_2020), rgb, c.params_a.w), vec3<f32>(0.0));
    }
    if ((c.color_flags & COLOR_FLAG_OUTPUT_IS_SDR) != 0u) {
        return rgb;
    }
    let sdr_white = max(c.params_a.x, 1e-4);
    if (c.input_kind == INPUT_KIND_DESKTOP_CHROME_SDR || c.tone_map_mode == 0u) {
        return rgb * sdr_white;
    }
    let peak_ratio = max(c.params_b.z, sdr_white) / sdr_white;
    let itm_knee = clamp(c.params_b.y, 0.0, 0.9999);
    let t = clamp((y_2020 - itm_knee) / max(1.0 - itm_knee, 1e-4), 0.0, 1.0);
    let smooth_t = t * t * (3.0 - 2.0 * t);
    if (c.tone_map_mode == 1u) {
        return rgb * (sdr_white * mix(1.0, peak_ratio, smooth_t));
    }
    let max_c = max(rgb.r, max(rgb.g, rgb.b));
    let min_c = min(rgb.r, min(rgb.g, rgb.b));
    let chroma_weight = clamp((max_c - min_c) / max(max_c, 1e-4), 0.0, 1.0);
    let gain = 1.0 + c.params_b.w * (peak_ratio - 1.0) * smooth_t * mix(0.35, 1.0, chroma_weight);
    return rgb * (sdr_white * gain);
}

fn map_path_b_linear(rgb_in: vec3<f32>, c: QuadColorUniforms) -> vec3<f32> {
    var rgb = max(
        mul_row_mat3(c.primaries_row0.xyz, c.primaries_row1.xyz, c.primaries_row2.xyz, rgb_in),
        vec3<f32>(0.0),
    );
    let target_peak = max(c.params_b.z, 1e-4);
    if (c.input_kind == INPUT_KIND_HLG) {
        let l_w = max(target_peak, 1.0);
        let gamma_hlg = 1.2 * pow(1.111, log2(max(l_w, 50.0) / 1000.0));
        let y_s = dot(rgb, BT2020_LUMA);
        rgb = select(
            vec3<f32>(0.0),
            l_w * pow(max(y_s, 1e-6), gamma_hlg - 1.0) * rgb,
            y_s > 1e-6,
        );
    }
    // Step B2: exposure trim before tone mapping.
    rgb = rgb * c.params_a.x;

    // Step B3: tone mapping on maxRGB.
    if (c.tone_map_mode == 1u) {
        rgb = bt2390_eetf_rgb(rgb, c.params_b.y, target_peak);
    } else if (c.tone_map_mode == 2u) {
        let l_metric = max(rgb.r, max(rgb.g, rgb.b));
        let knee = clamp(c.params_a.z, 0.50, 0.95) * target_peak;
        let headroom = max(target_peak - knee, 1e-4);
        if (l_metric > knee) {
            let excess = l_metric - knee;
            let l_out = knee + headroom * excess / (excess + headroom);
            rgb = rgb * (l_out / l_metric);
        }
    } else if (c.tone_map_mode == 3u) {
        rgb = min(rgb, vec3<f32>(target_peak));
    }

    // Step B4: perceptual PQ black-floor & midtone gamma trim.
    let black_off = c.params_b.x;
    let midtone_gamma = c.params_a.y;
    if (black_off != 0.0 || midtone_gamma != 1.0) {
        let target_peak_pq = max(linear_to_pq_scalar(target_peak / PQ_MAX_NITS), 1e-4);
        let unclipped = (c.color_flags & COLOR_FLAG_HDR_PASSTHROUGH_UNCLIPPED) != 0u;
        let upper_pq = select(target_peak_pq, 1.0, unclipped);
        var pq_rgb = linear_to_pq_vec3(clamp(rgb, vec3<f32>(0.0), vec3<f32>(PQ_MAX_NITS)) / PQ_MAX_NITS);
        pq_rgb = clamp(
            (pq_rgb + vec3<f32>(black_off)) / (1.0 + black_off / target_peak_pq),
            vec3<f32>(0.0),
            vec3<f32>(upper_pq),
        );
        let norm_pq = clamp(pq_rgb / target_peak_pq, vec3<f32>(0.0), vec3<f32>(1.0));
        let gamma_pq = target_peak_pq * safe_pow_vec3(norm_pq, vec3<f32>(midtone_gamma));
        pq_rgb = select(pq_rgb, gamma_pq, pq_rgb <= vec3<f32>(target_peak_pq));
        rgb = pq_to_linear_vec3(min(pq_rgb, vec3<f32>(1.0))) * PQ_MAX_NITS;
    }

    // Step B5: linear BT.2020 saturation.
    if (c.params_a.w != 1.0) {
        let y_b5 = dot(rgb, BT2020_LUMA);
        rgb = max(mix(vec3<f32>(y_b5), rgb, c.params_a.w), vec3<f32>(0.0));
    }
    return rgb;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    // Stage 1: Sample unconditionally (uniform control flow) & sanitize FP16 NaN/Inf/>65504.
    let sampled = textureSample(src_tex, src_sampler, in.uv);
    let q = u.quad;
    let c = u.color;
    let is_solid = (q.flags & FLAG_SOLID_COLOR) != 0u;
    let raw_input = select(sampled, q.solid_color, is_solid);
    let bits = bitcast<vec4<u32>>(raw_input);
    let non_finite = (bits & vec4<u32>(0x7f800000u)) == vec4<u32>(0x7f800000u);
    let bad = non_finite | (abs(raw_input) > vec4<f32>(65504.0));
    var color = select(raw_input, vec4<f32>(0.0), bad);
    if (!is_solid && (q.flags & FLAG_SWAP_RB) != 0u) {
        color = vec4<f32>(color.b, color.g, color.r, color.a);
    }
    let force_opaque = (q.flags & FLAG_FORCE_OPAQUE) != 0u;
    if (force_opaque) {
        color.a = 1.0;
    }

    let coverage = compute_coverage(in.local_pos);
    let alpha_scale = clamp(q.opacity, 0.0, 1.0) * coverage;

    // Stage 2: Linear BT.2020 nits passthrough fast-exit.
    if (c.input_kind == INPUT_KIND_LINEAR_BT2020_PASSTHROUGH) {
        if (alpha_scale <= 0.0) {
            discard;
        }
        return color * alpha_scale;
    }

    // Stage 3: Limited range expansion strictly before Stage 4 electrical un-premultiply.
    var rgb = color.rgb;
    if ((c.color_flags & COLOR_FLAG_LIMITED_RANGE) != 0u) {
        rgb = (rgb - vec3<f32>(c.params_c.y)) * c.params_c.z;
    }

    // Stage 4: Alpha mode & electrical un-premultiply.
    let safe_a = clamp(color.a, 0.0, 1.0);
    let alpha_mode = select(
        c.color_flags & 3u,
        2u,
        (q.flags & FLAG_TEXTURE_IS_STRAIGHT_ALPHA) != 0u,
    );
    if (alpha_mode == 0u && !force_opaque) {
        rgb = select(vec3<f32>(0.0), rgb / max(safe_a, 1e-5), safe_a > 1e-5);
    }

    // Stage 5a: EOTF / inverse-OETF decode ONLY.
    let is_path_a = c.input_kind == INPUT_KIND_SDR || c.input_kind == INPUT_KIND_DESKTOP_CHROME_SDR;
    if (is_path_a) {
        let b = c.params_b.x;
        if (c.input_kind == INPUT_KIND_SDR && alpha_mode != 1u && b != 0.0) {
            rgb = clamp((rgb + vec3<f32>(b)) / (1.0 + b), vec3<f32>(0.0), vec3<f32>(1.0));
        }
        rgb = decode_sdr_eotf(rgb, c.sdr_eotf_mode, c.params_a.y);
    } else if (c.input_kind == INPUT_KIND_PQ) {
        rgb = pq_to_linear_vec3(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0))) * PQ_MAX_NITS;
    } else if (c.input_kind == INPUT_KIND_HLG) {
        rgb = hlg_inverse_oetf_vec3(rgb);
    } else {
        rgb = rgb * c.params_b.w;
    }

    // Stage 5b: Optical un-premultiply + deferred electrical black-floor trim.
    if (alpha_mode == 1u && !force_opaque) {
        rgb = select(vec3<f32>(0.0), rgb / max(safe_a, 1e-5), safe_a > 1e-5);
    }
    if (c.input_kind == INPUT_KIND_SDR && alpha_mode == 1u && c.params_b.x != 0.0) {
        let b = c.params_b.x;
        var e = encode_sdr_oetf(rgb, c.sdr_eotf_mode, c.params_a.y);
        e = clamp((e + vec3<f32>(b)) / (1.0 + b), vec3<f32>(0.0), vec3<f32>(1.0));
        rgb = decode_sdr_eotf(e, c.sdr_eotf_mode, c.params_a.y);
    }

    // Stage 6a: Linear-light mapping.
    var out_rgb: vec3<f32>;
    if (is_path_a) {
        out_rgb = map_path_a_linear(rgb, c);
    } else {
        out_rgb = map_path_b_linear(rgb, c);
    }

    // Stage 6b: Shared SDR-output tail (exact SrgbPiecewise matching SdrFast).
    let output_is_sdr = (c.color_flags & COLOR_FLAG_OUTPUT_IS_SDR) != 0u;
    if (output_is_sdr) {
        if (!is_path_a) {
            out_rgb = out_rgb / max(c.params_c.x, 80.0);
        }
        out_rgb = bt2020_to_rec709_clamped(out_rgb);
        if ((c.color_flags & COLOR_FLAG_TARGET_IS_SRGB_FORMAT) == 0u) {
            out_rgb = encode_sdr_oetf(out_rgb, 0u, 2.2);
        }
    }

    // Stage 7: Final clamp & re-premultiply (discard gated strictly on alpha_scale).
    if (alpha_scale <= 0.0) {
        discard;
    }
    let safe_rgb = select(
        clamp(out_rgb, vec3<f32>(0.0), vec3<f32>(32768.0)),
        clamp(out_rgb, vec3<f32>(0.0), vec3<f32>(1.0)),
        output_is_sdr,
    );
    let a = safe_a * alpha_scale;
    return vec4<f32>(safe_rgb * a, a);
}
