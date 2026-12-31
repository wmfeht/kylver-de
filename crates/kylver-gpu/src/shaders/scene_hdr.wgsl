// SPDX-License-Identifier: MIT

// Linear optical BT.2020 HDR + color-managed SDR scene compositor shader (`scene_hdr.wgsl`).
//
// Shares the exact 288-byte dynamic-offset uniform binding (`@group(0) @binding(0)`) with
// `scene.wgsl` (160B `QuadUniforms` + 128B `QuadColorUniforms`).
// Every 4-float uniform field is declared as `vec4<f32>` (never 4-element float arrays) and
// every 3x3 matrix uses explicit row dot products via `mul_row_mat3`.

const FLAG_SOLID_COLOR: u32 = 1u;
const FLAG_FORCE_OPAQUE: u32 = 2u;
const FLAG_SWAP_RB: u32 = 4u;
const FLAG_TEXTURE_IS_STRAIGHT_ALPHA: u32 = 8u;
const FLAG_CLIP_RECT: u32 = 16u;
const FLAG_EDGE_AA: u32 = 32u;
const FLAG_SCREEN_SPACE_UV: u32 = 64u;

const INPUT_KIND_SDR: u32 = 0u;
const INPUT_KIND_PQ: u32 = 1u;
const INPUT_KIND_HLG: u32 = 2u;
const INPUT_KIND_EXT_LINEAR: u32 = 3u;
const INPUT_KIND_DESKTOP_CHROME_SDR: u32 = 4u;
const INPUT_KIND_LINEAR_BT2020_PASSTHROUGH: u32 = 5u;
const INPUT_KIND_ICC_MATRIX_TRC: u32 = 6u;
const INPUT_KIND_ICC_LUT_3D: u32 = 7u;

const COLOR_FLAG_LIMITED_RANGE: u32 = 4u;
const COLOR_FLAG_OUTPUT_IS_SDR: u32 = 8u;
const COLOR_FLAG_TARGET_IS_SRGB_FORMAT: u32 = 16u;
const COLOR_FLAG_HDR_PASSTHROUGH_UNCLIPPED: u32 = 32u;
const COLOR_FLAG_CALIBRATED_SDR_LINEAR_BT2020: u32 = 64u;
const COLOR_FLAG_GAMUT_INTENT_RELATIVE: u32 = 128u;

const HLG_A: f32 = 0.17883277;
const HLG_B: f32 = 0.28466892;
const HLG_C: f32 = 0.55991073;

struct QuadUniforms {
    clip_row0: vec4<f32>,
    clip_row1: vec4<f32>,
    clip_row2: vec4<f32>,
    rect_size: vec2<f32>,
    opacity: f32,
    output_scale: f32,
    uv_origin: vec2<f32>,
    uv_size: vec2<f32>,
    solid_color: vec4<f32>,
    corner_radii_px: vec4<f32>,
    clip_rect: vec4<f32>,
    clip_corner_radii_px: vec4<f32>,
    flags: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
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
    black_params: vec4<f32>,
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

@group(2) @binding(0)
var icc_lut_3d: texture_3d<f32>;

@group(2) @binding(1)
var icc_trc_1d: texture_2d<f32>;

@group(2) @binding(2)
var icc_sampler: sampler;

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
    let pad = vec2<f32>(q.clip_row0.w, q.clip_row1.w);
    let has_pad = pad.x > 0.0 || pad.y > 0.0;
    let local_pos = mix(-pad, q.rect_size + pad, unit);
    let hp = vec3<f32>(local_pos, 1.0);
    let cx = dot(q.clip_row0.xyz, hp);
    let cy = dot(q.clip_row1.xyz, hp);
    let cw = max(dot(q.clip_row2.xyz, hp), 0.01);

    let safe_size = max(q.rect_size, vec2<f32>(1e-4, 1e-4));
    var out: VertexOut;
    out.clip_pos = vec4<f32>(cx, cy, 0.0, cw);
    out.local_pos = local_pos;
    out.uv = select(
        q.uv_origin + unit * q.uv_size,
        q.uv_origin + (local_pos / safe_size) * q.uv_size,
        has_pad,
    );
    return out;
}

fn decode_sdr_eotf(rgb: vec3<f32>, mode: u32, power_gamma: f32, bt1886_k: f32) -> vec3<f32> {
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
    if (mode == 4u) {
        let k = clamp(bt1886_k, 0.0, 0.999999);
        let lifted = max(
            (1.0 - k) * clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)) + vec3<f32>(k),
            vec3<f32>(0.0),
        );
        return safe_pow_vec3(lifted, vec3<f32>(2.4));
    }
    let g = clamp(power_gamma, 1.0, 10.0);
    return sign(rgb) * safe_pow_vec3(abs(rgb), vec3<f32>(g));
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

fn sd_rounded_box_screen(
    p: vec2<f32>,
    half_size: vec2<f32>,
    radius: f32,
    dpos_dx: vec2<f32>,
    dpos_dy: vec2<f32>,
    fixed_scale: f32,
) -> f32 {
    let q = abs(p) - half_size + vec2<f32>(radius, radius);
    let d_local = length(max(q, vec2<f32>(0.0, 0.0))) + min(max(q.x, q.y), 0.0) - radius;
    if (fixed_scale > 0.0) {
        return d_local * fixed_scale;
    }
    let sx = vec2<f32>(
        select(-1.0, 1.0, p.x >= 0.0),
        select(-1.0, 1.0, p.y >= 0.0),
    );
    let corner = q.x > 0.0 && q.y > 0.0;
    let corner_n = normalize(max(q, vec2<f32>(1e-5, 1e-5))) * sx;
    let edge_n = select(vec2<f32>(0.0, sx.y), vec2<f32>(sx.x, 0.0), q.x > q.y);
    let grad_local = select(edge_n, corner_n, corner);
    let dd = vec2<f32>(dot(grad_local, dpos_dx), dot(grad_local, dpos_dy));
    return d_local / max(length(dd), 1e-5);
}

fn select_corner_radius(p: vec2<f32>, radii: vec4<f32>) -> f32 {
    let top = select(radii.x, radii.y, p.x >= 0.0);
    let bottom = select(radii.w, radii.z, p.x >= 0.0);
    return select(top, bottom, p.y >= 0.0);
}

fn compute_coverage(local_pos: vec2<f32>, dpos_dx: vec2<f32>, dpos_dy: vec2<f32>) -> f32 {
    let q = u.quad;
    let aa_scale = q.clip_row2.w;
    var coverage = 1.0;
    let max_r = 0.5 * min(q.rect_size.x, q.rect_size.y);
    let max_corner = max(
        max(q.corner_radii_px.x, q.corner_radii_px.y),
        max(q.corner_radii_px.z, q.corner_radii_px.w),
    );
    let needs_edge_aa = max_corner > 0.0 || (q.flags & FLAG_EDGE_AA) != 0u;
    if (needs_edge_aa) {
        let half_size = 0.5 * q.rect_size;
        let p = local_pos - half_size;
        let r = clamp(select_corner_radius(p, q.corner_radii_px), 0.0, max_r);
        let d_screen = sd_rounded_box_screen(
            p,
            half_size,
            r,
            dpos_dx,
            dpos_dy,
            aa_scale,
        );
        coverage = 1.0 - smoothstep(-0.5, 0.5, d_screen);
    }
    if ((q.flags & FLAG_CLIP_RECT) != 0u) {
        let clip_size = max(q.clip_rect.zw, vec2<f32>(0.0, 0.0));
        let clip_half = 0.5 * clip_size;
        let clip_center = q.clip_rect.xy + clip_half;
        let clip_p = local_pos - clip_center;
        let clip_max_r = 0.5 * min(clip_size.x, clip_size.y);
        let clip_r = clamp(select_corner_radius(clip_p, q.clip_corner_radii_px), 0.0, clip_max_r);
        let d_clip_screen = sd_rounded_box_screen(
            clip_p,
            clip_half,
            clip_r,
            dpos_dx,
            dpos_dy,
            aa_scale,
        );
        let clip_coverage = 1.0 - smoothstep(-0.5, 0.5, d_clip_screen);
        coverage = min(coverage, clip_coverage);
    }
    return coverage;
}

fn compress_negative_to_bt2020(
    rgb: vec3<f32>,
    scale: f32,
    is_relative: bool,
    unclipped: bool,
) -> vec3<f32> {
    if (min(rgb.r, min(rgb.g, rgb.b)) >= 0.0) {
        return rgb;
    }
    let safe_scale = max(scale, 1e-4);
    let mapped = compress_bt2020_to_gamut(
        rgb / safe_scale,
        vec3<f32>(1.0, 0.0, 0.0),
        vec3<f32>(0.0, 1.0, 0.0),
        vec3<f32>(0.0, 0.0, 1.0),
        is_relative,
        unclipped,
    );
    return mapped * safe_scale;
}

fn map_path_a_linear(rgb_in: vec3<f32>, c: QuadColorUniforms) -> vec3<f32> {
    var rgb = mul_row_mat3(c.primaries_row0.xyz, c.primaries_row1.xyz, c.primaries_row2.xyz, rgb_in);
    var y_2020 = clamp(dot(rgb, BT2020_LUMA), 0.0, 1.0);
    let contrast = c.params_a.z;
    if (c.input_kind == INPUT_KIND_SDR && contrast != 1.0 && y_2020 > 1e-6) {
        let p = 0.18;
        let y_adj = select(
            1.0 - (1.0 - p) * safe_pow_f32((1.0 - y_2020) / (1.0 - p), contrast),
            p * safe_pow_f32(y_2020 / p, contrast),
            y_2020 <= p,
        );
        rgb = rgb * (y_adj / y_2020);
        y_2020 = y_adj;
    }
    if (c.params_a.w != 1.0) {
        rgb = mix(vec3<f32>(y_2020), rgb, c.params_a.w);
    }
    let output_is_sdr = (c.color_flags & COLOR_FLAG_OUTPUT_IS_SDR) != 0u;
    let calibrated_sdr_linear = (c.color_flags & COLOR_FLAG_CALIBRATED_SDR_LINEAR_BT2020) != 0u;
    let is_relative = (c.color_flags & COLOR_FLAG_GAMUT_INTENT_RELATIVE) != 0u;
    if (output_is_sdr) {
        if (calibrated_sdr_linear) {
            return compress_negative_to_bt2020(rgb, 1.0, is_relative, false);
        }
        return rgb;
    }
    rgb = compress_negative_to_bt2020(rgb, 1.0, is_relative, false);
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
    if (c.tone_map_mode == 2u) {
        let max_c = max(rgb.r, max(rgb.g, rgb.b));
        let min_c = min(rgb.r, min(rgb.g, rgb.b));
        let chroma_weight = clamp((max_c - min_c) / max(max_c, 1e-4), 0.0, 1.0);
        let gain = 1.0 + c.params_b.w * (peak_ratio - 1.0) * smooth_t * mix(0.35, 1.0, chroma_weight);
        return rgb * (sdr_white * gain);
    }
    return rgb * sdr_white;
}

fn map_path_b_linear(rgb_in: vec3<f32>, c: QuadColorUniforms) -> vec3<f32> {
    var rgb = mul_row_mat3(c.primaries_row0.xyz, c.primaries_row1.xyz, c.primaries_row2.xyz, rgb_in);
    let target_peak = max(c.params_b.z, 1e-4);
    let is_hlg = c.input_kind == INPUT_KIND_HLG;
    if (is_hlg) {
        let l_w = max(target_peak, 1.0);
        let gamma_hlg = 1.2 + 0.42 * log2(max(l_w, 50.0) / 1000.0) * 0.3010299956639812;
        let y_s = dot(rgb, BT2020_LUMA);
        rgb = select(
            vec3<f32>(0.0),
            l_w * pow(max(y_s, 1e-6), gamma_hlg - 1.0) * rgb,
            y_s > 1e-6,
        );
    }
    // Step B2: exposure trim before tone mapping.
    rgb = rgb * c.params_a.x;

    // Step B3: tone mapping on maxRGB (HLG bypasses E3 because pre-OETF^-1 lift anchors L_B).
    if (c.tone_map_mode == 1u) {
        let src_min = select(c.black_params.x, 0.0, is_hlg);
        let tgt_min = select(c.black_params.y, 0.0, is_hlg);
        rgb = bt2390_eetf_rgb_with_black(rgb, src_min, c.params_b.y, tgt_min, target_peak);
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

    let is_relative = (c.color_flags & COLOR_FLAG_GAMUT_INTENT_RELATIVE) != 0u;
    let unclipped = (c.color_flags & COLOR_FLAG_HDR_PASSTHROUGH_UNCLIPPED) != 0u;
    let output_is_sdr = (c.color_flags & COLOR_FLAG_OUTPUT_IS_SDR) != 0u;
    let calibrated_sdr_linear = (c.color_flags & COLOR_FLAG_CALIBRATED_SDR_LINEAR_BT2020) != 0u;

    // Step B4: perceptual PQ black-floor & uniform maxRGB midtone gamma trim.
    let black_off = c.params_b.x;
    let midtone_gamma = c.params_a.y;
    let has_b4 = black_off != 0.0 || midtone_gamma != 1.0;
    let has_b5 = c.params_a.w != 1.0;
    let compress_scale = select(
        target_peak,
        max(c.params_c.x, 80.0),
        output_is_sdr && (calibrated_sdr_linear || (has_b5 && !has_b4)),
    );
    if (has_b4 || has_b5 || !output_is_sdr || calibrated_sdr_linear) {
        rgb = compress_negative_to_bt2020(rgb, compress_scale, is_relative, unclipped);
    }
    if (has_b4) {
        let target_peak_pq = max(linear_to_pq_scalar(target_peak / PQ_MAX_NITS), 1e-4);
        let upper_pq = select(target_peak_pq, 1.0, unclipped);
        let denom = max(1.0 + black_off / target_peak_pq, 1e-4);
        var pq_rgb = linear_to_pq_vec3(clamp(rgb, vec3<f32>(0.0), vec3<f32>(PQ_MAX_NITS)) / PQ_MAX_NITS);
        pq_rgb = clamp(
            (pq_rgb + vec3<f32>(black_off)) / denom,
            vec3<f32>(0.0),
            vec3<f32>(upper_pq),
        );
        let max_pq = max(pq_rgb.r, max(pq_rgb.g, pq_rgb.b));
        if (midtone_gamma != 1.0 && max_pq > 1e-6 && max_pq <= target_peak_pq) {
            let norm_pq = clamp(max_pq / target_peak_pq, 0.0, 1.0);
            let new_max_pq = target_peak_pq * safe_pow_f32(norm_pq, midtone_gamma);
            pq_rgb = clamp(pq_rgb * (new_max_pq / max_pq), vec3<f32>(0.0), vec3<f32>(upper_pq));
        }
        rgb = pq_to_linear_vec3(min(pq_rgb, vec3<f32>(1.0))) * PQ_MAX_NITS;
    }

    // Step B5: linear BT.2020 saturation.
    if (has_b5) {
        let y_b5 = dot(rgb, BT2020_LUMA);
        rgb = max(mix(vec3<f32>(y_b5), rgb, c.params_a.w), vec3<f32>(0.0));
    }
    return rgb;
}

fn sanitize_hdr_sample(raw_input: vec4<f32>, is_solid: bool, q: QuadUniforms) -> vec4<f32> {
    let bits = bitcast<vec4<u32>>(raw_input);
    let non_finite = (bits & vec4<u32>(0x7f800000u)) == vec4<u32>(0x7f800000u);
    let bad = non_finite | (abs(raw_input) > vec4<f32>(65504.0));
    var color = select(raw_input, vec4<f32>(0.0), bad);
    if (!is_solid && (q.flags & FLAG_SWAP_RB) != 0u) {
        color = vec4<f32>(color.b, color.g, color.r, color.a);
    }
    if ((q.flags & FLAG_FORCE_OPAQUE) != 0u) {
        color.a = 1.0;
    }
    return color;
}

fn sample_icc_trc_1d(rgb: vec3<f32>) -> vec3<f32> {
    let clamped = clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    let dim = f32(max(textureDimensions(icc_trc_1d).x, 1u));
    let u = (clamped * (dim - 1.0) + vec3<f32>(0.5)) / dim;
    let r = textureSampleLevel(icc_trc_1d, icc_sampler, vec2<f32>(u.r, 0.5), 0.0).r;
    let g = textureSampleLevel(icc_trc_1d, icc_sampler, vec2<f32>(u.g, 0.5), 0.0).g;
    let b = textureSampleLevel(icc_trc_1d, icc_sampler, vec2<f32>(u.b, 0.5), 0.0).b;
    return vec3<f32>(r, g, b);
}

fn sample_icc_lut_3d(rgb: vec3<f32>) -> vec3<f32> {
    let clamped = clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    let dims = vec3<f32>(max(textureDimensions(icc_lut_3d), vec3<u32>(1u)));
    let uvw = (clamped * (dims - vec3<f32>(1.0)) + vec3<f32>(0.5)) / dims;
    return textureSampleLevel(icc_lut_3d, icc_sampler, uvw, 0.0).rgb;
}

fn decode_eotf_stage(
    rgb_in: vec3<f32>,
    c: QuadColorUniforms,
    alpha_mode: u32,
    is_path_a: bool,
) -> vec3<f32> {
    var rgb = rgb_in;
    if (c.input_kind == INPUT_KIND_ICC_MATRIX_TRC) {
        return sample_icc_trc_1d(rgb);
    }
    if (c.input_kind == INPUT_KIND_ICC_LUT_3D) {
        return sample_icc_lut_3d(rgb);
    }
    if (is_path_a) {
        let b = c.params_b.x;
        if (c.input_kind == INPUT_KIND_SDR && alpha_mode != 1u && b != 0.0) {
            rgb = clamp((rgb + vec3<f32>(b)) / (1.0 + b), vec3<f32>(0.0), vec3<f32>(1.0));
        }
        return decode_sdr_eotf(rgb, c.sdr_eotf_mode, c.params_a.y, c.params_c.w);
    }
    if (c.input_kind == INPUT_KIND_PQ) {
        return pq_to_linear_vec3(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0))) * PQ_MAX_NITS;
    }
    if (c.input_kind == INPUT_KIND_HLG) {
        let hlg_beta = clamp(c.black_params.z, 0.0, 1.0);
        let lifted = max((1.0 - hlg_beta) * rgb + vec3<f32>(hlg_beta), vec3<f32>(0.0));
        return hlg_inverse_oetf_vec3(lifted);
    }
    return rgb * c.params_b.w;
}

fn decode_tap_to_linear_premul(
    raw_sample: vec4<f32>,
    q: QuadUniforms,
    c: QuadColorUniforms,
    alpha_mode: u32,
    force_opaque: bool,
    is_path_a: bool,
) -> vec4<f32> {
    let color = sanitize_hdr_sample(raw_sample, false, q);
    if (c.input_kind == INPUT_KIND_LINEAR_BT2020_PASSTHROUGH) {
        return color;
    }
    var rgb = color.rgb;
    if ((c.color_flags & COLOR_FLAG_LIMITED_RANGE) != 0u) {
        rgb = (rgb - vec3<f32>(c.params_c.y)) * c.params_c.z;
    }
    let safe_a = clamp(color.a, 0.0, 1.0);
    if (alpha_mode == 0u && !force_opaque) {
        rgb = select(vec3<f32>(0.0), rgb / max(safe_a, 1e-5), safe_a > 1e-5);
    }
    rgb = decode_eotf_stage(rgb, c, alpha_mode, is_path_a);
    if (alpha_mode != 1u && !force_opaque) {
        rgb = rgb * safe_a;
    }
    return vec4<f32>(rgb, safe_a);
}

fn sample_hdr_filtered_linear_premul(
    uv: vec2<f32>,
    duv_dx: vec2<f32>,
    duv_dy: vec2<f32>,
    tex_size: vec2<f32>,
    uv_min: vec2<f32>,
    uv_max: vec2<f32>,
    footprint: f32,
    q: QuadUniforms,
    c: QuadColorUniforms,
    alpha_mode: u32,
    force_opaque: bool,
    is_path_a: bool,
) -> vec4<f32> {
    // Load integer texels directly so hardware bilinear filtering cannot blend
    // electrical-space values before EOTF decoding.
    let max_idx = max(vec2<i32>(tex_size) - vec2<i32>(1, 1), vec2<i32>(0, 0));
    let min_tx = clamp(vec2<i32>(floor(uv_min * tex_size + vec2<f32>(1e-4))), vec2<i32>(0, 0), max_idx);
    let max_tx = max(
        clamp(vec2<i32>(ceil(uv_max * tex_size - vec2<f32>(1e-4))) - vec2<i32>(1, 1), vec2<i32>(0, 0), max_idx),
        min_tx,
    );
    let base_px = uv * tex_size;
    let dx_px = duv_dx * tex_size;
    let dy_px = duv_dy * tex_size;

    if (footprint > 2.25) {
        let step = 1.0 / 3.0;
        var acc = vec4<f32>(0.0);
        for (var oy = -1; oy <= 1; oy = oy + 1) {
            for (var ox = -1; ox <= 1; ox = ox + 1) {
                let tap_px = base_px + dx_px * (f32(ox) * step) + dy_px * (f32(oy) * step);
                let tx = clamp(vec2<i32>(floor(tap_px)), min_tx, max_tx);
                let raw = textureLoad(src_tex, tx, 0);
                acc = acc + decode_tap_to_linear_premul(raw, q, c, alpha_mode, force_opaque, is_path_a);
            }
        }
        return acc * (1.0 / 9.0);
    }

    let t0 = clamp(vec2<i32>(floor(base_px + dx_px * -0.375 + dy_px * -0.125)), min_tx, max_tx);
    let t1 = clamp(vec2<i32>(floor(base_px + dx_px * 0.125 + dy_px * -0.375)), min_tx, max_tx);
    let t2 = clamp(vec2<i32>(floor(base_px + dx_px * 0.375 + dy_px * 0.125)), min_tx, max_tx);
    let t3 = clamp(vec2<i32>(floor(base_px + dx_px * -0.125 + dy_px * 0.375)), min_tx, max_tx);
    let s0 = decode_tap_to_linear_premul(textureLoad(src_tex, t0, 0), q, c, alpha_mode, force_opaque, is_path_a);
    let s1 = decode_tap_to_linear_premul(textureLoad(src_tex, t1, 0), q, c, alpha_mode, force_opaque, is_path_a);
    let s2 = decode_tap_to_linear_premul(textureLoad(src_tex, t2, 0), q, c, alpha_mode, force_opaque, is_path_a);
    let s3 = decode_tap_to_linear_premul(textureLoad(src_tex, t3, 0), q, c, alpha_mode, force_opaque, is_path_a);
    return (s0 + s1 + s2 + s3) * 0.25;
}

fn screen_space_uv(clip_xy: vec2<f32>, inv_fb_size: vec2<f32>, transform_code: u32) -> vec2<f32> {
    let f = clamp(clip_xy * inv_fb_size, vec2<f32>(0.0), vec2<f32>(1.0));
    switch transform_code {
        case 1u: { return vec2<f32>(1.0 - f.y, f.x); }
        case 2u: { return vec2<f32>(1.0 - f.x, 1.0 - f.y); }
        case 3u: { return vec2<f32>(f.y, 1.0 - f.x); }
        case 4u: { return vec2<f32>(1.0 - f.x, f.y); }
        case 5u: { return vec2<f32>(f.y, f.x); }
        case 6u: { return vec2<f32>(f.x, 1.0 - f.y); }
        case 7u: { return vec2<f32>(1.0 - f.y, 1.0 - f.x); }
        default: { return f; }
    }
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    // Compute derivatives in uniform control flow before branching.
    let q = u.quad;
    let c = u.color;
    let tex_size = vec2<f32>(textureDimensions(src_tex));
    let sample_uv = select(
        in.uv,
        screen_space_uv(in.clip_pos.xy, q.solid_color.xy, q._pad0),
        (q.flags & FLAG_SCREEN_SPACE_UV) != 0u,
    );
    let duv_dx = dpdx(sample_uv);
    let duv_dy = dpdy(sample_uv);
    let dpos_dx = dpdx(in.local_pos);
    let dpos_dy = dpdy(in.local_pos);
    let footprint = max(length(duv_dx * tex_size), length(duv_dy * tex_size));
    let is_solid = (q.flags & FLAG_SOLID_COLOR) != 0u;
    let force_opaque = (q.flags & FLAG_FORCE_OPAQUE) != 0u;
    let alpha_mode = select(
        c.color_flags & 3u,
        2u,
        (q.flags & FLAG_TEXTURE_IS_STRAIGHT_ALPHA) != 0u,
    );
    let is_path_a = c.input_kind == INPUT_KIND_SDR
        || c.input_kind == INPUT_KIND_DESKTOP_CHROME_SDR
        || c.input_kind == INPUT_KIND_ICC_MATRIX_TRC
        || c.input_kind == INPUT_KIND_ICC_LUT_3D;

    let uv_min = min(q.uv_origin, q.uv_origin + q.uv_size);
    let uv_max = max(q.uv_origin, q.uv_origin + q.uv_size);
    let tex_half = vec2<f32>(0.5) / max(tex_size, vec2<f32>(1.0));
    let uv_mid = 0.5 * (uv_min + uv_max);
    let clamp_min = min(uv_min + tex_half, uv_mid);
    let clamp_max = max(uv_max - tex_half, uv_mid);

    let coverage = compute_coverage(in.local_pos, dpos_dx, dpos_dy);
    let alpha_scale = clamp(q.opacity, 0.0, 1.0) * coverage;

    var rgb: vec3<f32>;
    var safe_a: f32;

    if (!is_solid && footprint > 1.25) {
        let filtered = sample_hdr_filtered_linear_premul(
            sample_uv, duv_dx, duv_dy, tex_size, uv_min, uv_max, footprint,
            q, c, alpha_mode, force_opaque, is_path_a,
        );
        if (c.input_kind == INPUT_KIND_LINEAR_BT2020_PASSTHROUGH) {
            if (alpha_scale <= 0.0) {
                discard;
            }
            return filtered * alpha_scale;
        }
        safe_a = clamp(filtered.a, 0.0, 1.0);
        rgb = select(vec3<f32>(0.0), filtered.rgb / max(safe_a, 1e-5), safe_a > 1e-5);
    } else {
        let raw_input = select(
            textureSampleLevel(src_tex, src_sampler, clamp(sample_uv, clamp_min, clamp_max), 0.0),
            q.solid_color,
            is_solid,
        );
        let color = sanitize_hdr_sample(raw_input, is_solid, q);
        if (c.input_kind == INPUT_KIND_LINEAR_BT2020_PASSTHROUGH) {
            if (alpha_scale <= 0.0) {
                discard;
            }
            return color * alpha_scale;
        }
        rgb = color.rgb;
        if ((c.color_flags & COLOR_FLAG_LIMITED_RANGE) != 0u) {
            rgb = (rgb - vec3<f32>(c.params_c.y)) * c.params_c.z;
        }
        safe_a = clamp(color.a, 0.0, 1.0);
        if (alpha_mode == 0u && !force_opaque) {
            rgb = select(vec3<f32>(0.0), rgb / max(safe_a, 1e-5), safe_a > 1e-5);
        }
        rgb = decode_eotf_stage(rgb, c, alpha_mode, is_path_a);
        if (alpha_mode == 1u && !force_opaque) {
            rgb = select(vec3<f32>(0.0), rgb / max(safe_a, 1e-5), safe_a > 1e-5);
        }
    }

    // Deferred electrical black-floor trim for optically premultiplied SDR inputs.
    if (c.input_kind == INPUT_KIND_SDR && alpha_mode == 1u && c.params_b.x != 0.0) {
        let b = c.params_b.x;
        let k = clamp(c.params_c.w, 0.0, 0.999999);
        var e = encode_sdr_oetf(rgb, c.sdr_eotf_mode, c.params_a.y);
        if (c.sdr_eotf_mode == 4u && k > 0.0) {
            e = clamp((e - vec3<f32>(k)) / (1.0 - k), vec3<f32>(0.0), vec3<f32>(1.0));
        }
        e = clamp((e + vec3<f32>(b)) / (1.0 + b), vec3<f32>(0.0), vec3<f32>(1.0));
        rgb = decode_sdr_eotf(e, c.sdr_eotf_mode, c.params_a.y, c.params_c.w);
    }

    // Stage 6a: Linear-light mapping.
    var out_rgb: vec3<f32>;
    if (is_path_a) {
        out_rgb = map_path_a_linear(rgb, c);
    } else {
        out_rgb = map_path_b_linear(rgb, c);
    }

    // Stage 6b: Shared SDR-output tail (skipped in calibrated linear BT.2020 inter-pass mode).
    let output_is_sdr = (c.color_flags & COLOR_FLAG_OUTPUT_IS_SDR) != 0u;
    if (output_is_sdr) {
        if (!is_path_a) {
            out_rgb = out_rgb / max(c.params_c.x, 80.0);
        }
        if ((c.color_flags & COLOR_FLAG_CALIBRATED_SDR_LINEAR_BT2020) == 0u) {
            let is_relative = (c.color_flags & COLOR_FLAG_GAMUT_INTENT_RELATIVE) != 0u;
            out_rgb = compress_bt2020_to_gamut(
                out_rgb,
                BT2020_TO_REC709_R0,
                BT2020_TO_REC709_R1,
                BT2020_TO_REC709_R2,
                is_relative,
                false,
            );
            if ((c.color_flags & COLOR_FLAG_TARGET_IS_SRGB_FORMAT) == 0u) {
                out_rgb = encode_sdr_oetf(out_rgb, 0u, 2.2);
            }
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
