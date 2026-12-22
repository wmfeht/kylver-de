// SPDX-License-Identifier: MIT

// Final HDR output encode pass (`hdr_output.wgsl`).
//
// Consumes linear optical BT.2020 nits (`Rgba16Float`, `1.0 = 1.0 cd/m²`) or normalized
// linear BT.2020 `[0.0, 1.0]` for calibrated SDR inter-pass mode and encodes to:
// - mode 0 (`HdrPqScanout`): dimmer -> linear Night Light -> [0, effective_peak_nits] -> optional
//   1D shaper + 3D LUT -> ST 2084 PQ + black-safe spatial TPDF dither + optional R/B swap.
// - mode 1 (`HdrLinearBt2020`): linear passthrough with mirror letterbox & transform.
// - mode 2 (`SdrSrgb`): scene-peak BT.2390 -> Rec.709 gamut clamp -> OETF (or calibrated SDR
//   BT.2020 Night Light -> Rec.709 -> OETF -> optional 1D shaper + 3D LUT -> `*Srgb` compensation).
// - `FLAG_RAW_PATCH_BYPASS`: exact patch/surround code values ignoring dimmer, Night Light,
//   peak clamp, and dither (preserving `FLAG_SWAP_RB` on `XR30`/`AR30` for all encodings).

const ENCODE_MODE_HDR_PQ: u32 = 0u;
const ENCODE_MODE_HDR_LINEAR: u32 = 1u;
const ENCODE_MODE_SDR_SRGB: u32 = 2u;

const FLAG_TARGET_IS_SRGB: u32 = 1u;
const FLAG_SWAP_RB: u32 = 2u;
const FLAG_HAS_LETTERBOX: u32 = 4u;
const FLAG_CALIBRATION_LUT_ACTIVE: u32 = 8u;
const FLAG_LUT_OUTPUT_IS_ENCODED: u32 = 16u;
const FLAG_LUT_TETRAHEDRAL: u32 = 32u;
const FLAG_RAW_PATCH_BYPASS: u32 = 64u;
const LUT_SHAPER_MODE_SHIFT: u32 = 7u;
const LUT_SHAPER_MODE_MASK: u32 = 0x180u;

const LUT_SHAPER_LINEAR: u32 = 0u;
const LUT_SHAPER_PQ: u32 = 1u;
const LUT_SHAPER_SDR_ELECTRICAL: u32 = 2u;

struct HdrOutputUniforms {
    night_light_row0: vec4<f32>,
    night_light_row1: vec4<f32>,
    night_light_row2: vec4<f32>,
    dst_rect: vec4<f32>,
    output_and_scale: vec4<f32>,
    sdr_and_dither: vec4<f32>,
    params_u: vec4<u32>,
    lut_domain_min: vec4<f32>,
    lut_domain_span: vec4<f32>,
    patch_rect_px: vec4<f32>,
    patch_rgb: vec4<f32>,
    patch_surround: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u: HdrOutputUniforms;

@group(1) @binding(0)
var scene_tex: texture_2d<f32>;

@group(1) @binding(1)
var linear_sampler: sampler;

@group(2) @binding(0)
var cal_lut_3d: texture_3d<f32>;

@group(2) @binding(1)
var cal_shaper_1d: texture_2d<f32>;

@group(2) @binding(2)
var cal_lut_sampler: sampler;

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    return vec4<f32>(positions[vid], 0.0, 1.0);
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

fn apply_spatial_dither(val: vec3<f32>, frag_xy: vec2<f32>, dither_scale: f32) -> vec3<f32> {
    if (dither_scale <= 0.0) {
        return val;
    }
    let dithered = clamp(
        val + vec3<f32>(spatial_tpdf(frag_xy) * dither_scale),
        vec3<f32>(0.0),
        vec3<f32>(1.0),
    );
    return select(dithered, val, (val <= vec3<f32>(0.0)) | (val >= vec3<f32>(1.0)));
}

fn compensate_srgb_target(encoded_rgb: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        decode_srgb_piecewise_scalar(encoded_rgb.r),
        decode_srgb_piecewise_scalar(encoded_rgb.g),
        decode_srgb_piecewise_scalar(encoded_rgb.b),
    );
}

fn apply_lut_shaper_domain(u0: vec3<f32>) -> vec3<f32> {
    let dmin = u.lut_domain_min.xyz;
    let dspan = max(u.lut_domain_span.xyz, vec3<f32>(1e-6));
    let norm = clamp((u0 - dmin) / dspan, vec3<f32>(0.0), vec3<f32>(1.0));
    let shaper_size = u.lut_domain_span.w;
    if (shaper_size > 1.0) {
        let s_coord = ((shaper_size - 1.0) * norm + 0.5) / shaper_size;
        let r = textureSampleLevel(cal_shaper_1d, cal_lut_sampler, vec2<f32>(s_coord.r, 0.5), 0.0).r;
        let g = textureSampleLevel(cal_shaper_1d, cal_lut_sampler, vec2<f32>(s_coord.g, 0.5), 0.0).g;
        let b = textureSampleLevel(cal_shaper_1d, cal_lut_sampler, vec2<f32>(s_coord.b, 0.5), 0.0).b;
        return clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0));
    }
    return norm;
}

fn load_lut_texel(coord: vec3<i32>) -> vec3<f32> {
    return textureLoad(cal_lut_3d, coord, 0).rgb;
}

fn sample_lut_trilinear(u1: vec3<f32>, lut_size: f32) -> vec3<f32> {
    let n = max(lut_size, 1.0);
    let t = ((n - 1.0) * clamp(u1, vec3<f32>(0.0), vec3<f32>(1.0)) + 0.5) / n;
    return textureSampleLevel(cal_lut_3d, cal_lut_sampler, t, 0.0).rgb;
}

fn sample_lut_tetrahedral(u1: vec3<f32>, lut_size: f32) -> vec3<f32> {
    let n = max(i32(round(lut_size)), 1);
    let max_idx = vec3<i32>(n - 1);
    let p = clamp(u1, vec3<f32>(0.0), vec3<f32>(1.0)) * f32(n - 1);
    let i0 = clamp(vec3<i32>(floor(p)), vec3<i32>(0), max_idx);
    let i1 = min(i0 + vec3<i32>(1), max_idx);
    let f = p - vec3<f32>(i0);

    let c000 = load_lut_texel(i0);
    let c111 = load_lut_texel(i1);
    if (f.r >= f.g) {
        if (f.g >= f.b) {
            let c100 = load_lut_texel(vec3<i32>(i1.x, i0.y, i0.z));
            let c110 = load_lut_texel(vec3<i32>(i1.x, i1.y, i0.z));
            return c000 + f.r * (c100 - c000) + f.g * (c110 - c100) + f.b * (c111 - c110);
        } else if (f.r >= f.b) {
            let c100 = load_lut_texel(vec3<i32>(i1.x, i0.y, i0.z));
            let c101 = load_lut_texel(vec3<i32>(i1.x, i0.y, i1.z));
            return c000 + f.r * (c100 - c000) + f.b * (c101 - c100) + f.g * (c111 - c101);
        } else {
            let c001 = load_lut_texel(vec3<i32>(i0.x, i0.y, i1.z));
            let c101 = load_lut_texel(vec3<i32>(i1.x, i0.y, i1.z));
            return c000 + f.b * (c001 - c000) + f.r * (c101 - c001) + f.g * (c111 - c101);
        }
    } else if (f.g >= f.b) {
        if (f.r >= f.b) {
            let c010 = load_lut_texel(vec3<i32>(i0.x, i1.y, i0.z));
            let c110 = load_lut_texel(vec3<i32>(i1.x, i1.y, i0.z));
            return c000 + f.g * (c010 - c000) + f.r * (c110 - c010) + f.b * (c111 - c110);
        } else {
            let c010 = load_lut_texel(vec3<i32>(i0.x, i1.y, i0.z));
            let c011 = load_lut_texel(vec3<i32>(i0.x, i1.y, i1.z));
            return c000 + f.g * (c010 - c000) + f.b * (c011 - c010) + f.r * (c111 - c011);
        }
    } else {
        let c001 = load_lut_texel(vec3<i32>(i0.x, i0.y, i1.z));
        let c011 = load_lut_texel(vec3<i32>(i0.x, i1.y, i1.z));
        return c000 + f.b * (c001 - c000) + f.g * (c011 - c001) + f.r * (c111 - c011);
    }
}

fn sample_calibration_lut(u0: vec3<f32>, lut_size: f32, use_tetra: bool) -> vec3<f32> {
    let u1 = apply_lut_shaper_domain(u0);
    if (use_tetra) {
        return sample_lut_tetrahedral(u1, lut_size);
    }
    return sample_lut_trilinear(u1, lut_size);
}

fn evaluate_raw_patch(
    frag_xy: vec2<f32>,
    lut_active: bool,
    lut_size: f32,
    use_tetra: bool,
    target_is_srgb: bool,
    swap_rb: bool,
) -> vec4<f32> {
    let pr = u.patch_rect_px;
    let in_patch = frag_xy.x >= pr.x
        && frag_xy.y >= pr.y
        && frag_xy.x < pr.x + pr.z
        && frag_xy.y < pr.y + pr.w;
    let surround_rgb = vec3<f32>(u.patch_rgb.w, u.patch_surround.x, u.patch_surround.y);
    var patch_val = select(surround_rgb, u.patch_rgb.xyz, in_patch);
    let patch_enc = u.patch_surround.z;
    if (patch_enc > 0.5 && patch_enc < 1.5) {
        patch_val = linear_to_pq_vec3(
            clamp(patch_val, vec3<f32>(0.0), vec3<f32>(PQ_MAX_NITS)) / PQ_MAX_NITS,
        );
    } else {
        patch_val = clamp(patch_val, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    if (lut_active) {
        patch_val = clamp(
            sample_calibration_lut(patch_val, lut_size, use_tetra),
            vec3<f32>(0.0),
            vec3<f32>(1.0),
        );
    }
    if (patch_enc >= 1.5 && target_is_srgb) {
        patch_val = compensate_srgb_target(patch_val);
    }
    if (swap_rb) {
        patch_val = patch_val.bgr;
    }
    return vec4<f32>(clamp(patch_val, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}

@fragment
fn fs_main(@builtin(position) frag_pos: vec4<f32>) -> @location(0) vec4<f32> {
    let flags = u.params_u.y;
    let target_is_srgb = (flags & FLAG_TARGET_IS_SRGB) != 0u;
    let swap_rb = (flags & FLAG_SWAP_RB) != 0u;
    let has_letterbox = (flags & FLAG_HAS_LETTERBOX) != 0u;
    let lut_active = (flags & FLAG_CALIBRATION_LUT_ACTIVE) != 0u;
    let lut_output_is_encoded = (flags & FLAG_LUT_OUTPUT_IS_ENCODED) != 0u;
    let use_tetra = (flags & FLAG_LUT_TETRAHEDRAL) != 0u;
    let raw_patch_bypass = (flags & FLAG_RAW_PATCH_BYPASS) != 0u;
    let shaper_mode = (flags & LUT_SHAPER_MODE_MASK) >> LUT_SHAPER_MODE_SHIFT;
    let lut_size = u.lut_domain_min.w;

    if (raw_patch_bypass) {
        return evaluate_raw_patch(
            frag_pos.xy,
            lut_active,
            lut_size,
            use_tetra,
            target_is_srgb,
            swap_rb,
        );
    }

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
    let sampled = textureSampleLevel(scene_tex, linear_sampler, src_uv, 0.0);

    let bits = bitcast<vec4<u32>>(sampled);
    let non_finite = (bits & vec4<u32>(0x7f800000u)) == vec4<u32>(0x7f800000u);
    let clean = select(sampled, vec4<f32>(0.0), non_finite);

    let dimmer = clamp(u.output_and_scale.z, 0.25, 1.0);
    var l_nits = max(clean.rgb, vec3<f32>(0.0)) * dimmer;

    l_nits = max(
        mul_row_mat3(
            u.night_light_row0.xyz,
            u.night_light_row1.xyz,
            u.night_light_row2.xyz,
            l_nits,
        ),
        vec3<f32>(0.0),
    );

    let mode = u.params_u.x;
    let calibrated_sdr = mode == ENCODE_MODE_SDR_SRGB && lut_active;
    // Calibrated SDR intermediate targets store normalized [0.0, 1.0] linear BT.2020, not nits.
    let effective_peak = select(max(u.output_and_scale.w, 1.0), 1.0, calibrated_sdr);
    l_nits = clamp(l_nits, vec3<f32>(0.0), vec3<f32>(effective_peak));

    let dither_scale = u.sdr_and_dither.w;
    var out_color = vec4<f32>(l_nits, clamp(clean.a, 0.0, 1.0));

    if (mode == ENCODE_MODE_HDR_PQ) {
        var pq: vec3<f32>;
        if (lut_active) {
            let u0 = select(
                clamp(l_nits, vec3<f32>(0.0), vec3<f32>(1.0)),
                linear_to_pq_vec3(
                    clamp(l_nits, vec3<f32>(0.0), vec3<f32>(PQ_MAX_NITS)) / PQ_MAX_NITS,
                ),
                shaper_mode == LUT_SHAPER_PQ,
            );
            let lut_out = sample_calibration_lut(u0, lut_size, use_tetra);
            if (lut_output_is_encoded) {
                pq = clamp(lut_out, vec3<f32>(0.0), vec3<f32>(1.0));
            } else {
                pq = linear_to_pq_vec3(
                    clamp(lut_out, vec3<f32>(0.0), vec3<f32>(PQ_MAX_NITS)) / PQ_MAX_NITS,
                );
            }
        } else {
            pq = linear_to_pq_vec3(
                clamp(l_nits, vec3<f32>(0.0), vec3<f32>(PQ_MAX_NITS)) / PQ_MAX_NITS,
            );
        }
        pq = apply_spatial_dither(pq, frag_pos.xy, dither_scale);
        if (swap_rb) {
            pq = pq.bgr;
        }
        out_color = vec4<f32>(pq, 1.0);
    } else if (mode == ENCODE_MODE_SDR_SRGB) {
        let oetf_mode = u.params_u.z;
        let oetf_gamma = u.sdr_and_dither.z;
        var out_rgb: vec3<f32>;
        var lin_for_srgb_bypass = vec3<f32>(0.0);
        var skip_srgb_decode = false;
        if (lut_active) {
            var u0: vec3<f32>;
            if (shaper_mode == LUT_SHAPER_SDR_ELECTRICAL) {
                let lin_709 = bt2020_to_rec709_clamped(l_nits);
                u0 = encode_sdr_oetf(lin_709, oetf_mode, oetf_gamma);
            } else {
                u0 = clamp(l_nits, vec3<f32>(0.0), vec3<f32>(1.0));
            }
            let lut_out = clamp(
                sample_calibration_lut(u0, lut_size, use_tetra),
                vec3<f32>(0.0),
                vec3<f32>(1.0),
            );
            if (lut_output_is_encoded) {
                out_rgb = lut_out;
            } else {
                out_rgb = encode_sdr_oetf(lut_out, oetf_mode, oetf_gamma);
                lin_for_srgb_bypass = lut_out;
                skip_srgb_decode = oetf_mode == 0u;
            }
        } else {
            let sdr_white = max(u.sdr_and_dither.x, 1.0);
            let source_max = max(u.sdr_and_dither.y, 0.0);
            let mapped = bt2390_eetf_rgb(l_nits, source_max, sdr_white);
            let lin_709 = bt2020_to_rec709_clamped(mapped / sdr_white);
            out_rgb = encode_sdr_oetf(lin_709, oetf_mode, oetf_gamma);
            lin_for_srgb_bypass = lin_709;
            skip_srgb_decode = oetf_mode == 0u;
        }
        out_rgb = apply_spatial_dither(out_rgb, frag_pos.xy, dither_scale);
        if (target_is_srgb) {
            if (skip_srgb_decode && dither_scale <= 0.0) {
                out_rgb = lin_for_srgb_bypass;
            } else {
                out_rgb = compensate_srgb_target(out_rgb);
            }
        }
        if (swap_rb) {
            out_rgb = out_rgb.bgr;
        }
        out_color = vec4<f32>(clamp(out_rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
    }

    return select(vec4<f32>(0.0, 0.0, 0.0, 1.0), out_color, inside);
}
