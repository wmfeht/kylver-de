// SPDX-License-Identifier: MIT

// Fused 2x2-quad single-pass capture compute shader (`capture_fused.wgsl`).
// Prepended with `hdr_common.wgsl` and a target-specific `store_quad` prelude via
// `pipelines.rs`, then compiled to SPIR-V 1.3 via `rune-wgsl::compile_to_spv`.

const FUSED_COLOR_PASSTHROUGH: u32 = 0u;
const FUSED_COLOR_HDR_TO_SDR: u32 = 1u;
const FUSED_COLOR_HDR_TO_PQ10: u32 = 2u;

const FUSED_FILTER_NEAREST_1TO1: u32 = 0u;
const FUSED_FILTER_BILINEAR: u32 = 1u;
const FUSED_FILTER_AREA_DOWNSCALE: u32 = 2u;

const FUSED_FLAG_SWAP_RB: u32 = 1u;
const FUSED_FLAG_FORCE_OPAQUE: u32 = 2u;
const FUSED_FLAG_ENCODE_SRGB: u32 = 4u;
const FUSED_FLAG_SRC_PQ10: u32 = 8u;
const FUSED_FLAG_SRC_SWAP_RB: u32 = 16u;
const FUSED_FLAG_PRESERVE_CONTENTS: u32 = 32u;
const FUSED_FLAG_FULL_RANGE_YUV: u32 = 64u;
const FUSED_FLAG_HAS_CURSOR: u32 = 128u;
const FUSED_FLAG_CURSOR_PREMULTIPLIED: u32 = 256u;
const FUSED_FLAG_CURSOR_SDR_TO_LINEAR: u32 = 512u;

const BT709_LUMA_R: f32 = 0.2126;
const BT709_LUMA_G: f32 = 0.7152;
const BT709_LUMA_B: f32 = 0.0722;
const BT709_CB_DIV: f32 = 1.8556;
const BT709_CR_DIV: f32 = 1.5748;

const BT2020_CB_DIV: f32 = 1.8814;
const BT2020_CR_DIV: f32 = 1.4746;

struct FusedCaptureUniforms {
    crop_rect: vec4<u32>,
    damage_rect: vec4<u32>,
    src_and_dst_size: vec4<u32>,
    modes: vec4<u32>,
    cursor_rect: vec4<f32>,
    hdr_params: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u: FusedCaptureUniforms;

@group(0) @binding(1)
var src_tex: texture_2d<f32>;

@group(0) @binding(2)
var src_sampler: sampler;

@group(0) @binding(3)
var cursor_tex: texture_2d<f32>;

fn fused_inverse_transform_uv(uv: vec2<f32>, transform: u32) -> vec2<f32> {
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

fn transform_swaps_axes(transform: u32) -> bool {
    return transform == 1u || transform == 3u || transform == 5u || transform == 7u;
}

fn sanitize_sample(s: vec4<f32>, src_swap_rb: bool) -> vec4<f32> {
    let bits = bitcast<vec4<u32>>(s);
    let non_finite = (bits & vec4<u32>(0x7f800000u)) == vec4<u32>(0x7f800000u);
    var clean = select(s, vec4<f32>(0.0), non_finite);
    if (src_swap_rb) {
        clean = vec4<f32>(clean.b, clean.g, clean.r, clean.a);
    }
    return clean;
}

fn sample_area_downscale(
    center_px: vec2<f32>,
    crop_min: vec2<f32>,
    crop_max: vec2<f32>,
    footprint: vec2<f32>,
    inv_src_size: vec2<f32>,
) -> vec4<f32> {
    let half_span = max(footprint * 0.5, vec2<f32>(0.5));
    let safe_min = crop_min + vec2<f32>(0.5);
    let safe_max = max(crop_max - vec2<f32>(0.5), safe_min);
    var accum = vec4<f32>(0.0);
    var wsum = 0.0;
    for (var oy = 0u; oy < 4u; oy = oy + 1u) {
        let fy = (f32(oy) + 0.5) / 4.0 * 2.0 - 1.0;
        let wy = 1.0 - 0.5 * abs(fy);
        for (var ox = 0u; ox < 4u; ox = ox + 1u) {
            let fx = (f32(ox) + 0.5) / 4.0 * 2.0 - 1.0;
            let wx = 1.0 - 0.5 * abs(fx);
            let w = wx * wy;
            let p = clamp(center_px + vec2<f32>(fx, fy) * half_span, safe_min, safe_max);
            accum = accum + textureSampleLevel(src_tex, src_sampler, p * inv_src_size, 0.0) * w;
            wsum = wsum + w;
        }
    }
    return accum / max(wsum, 1e-6);
}

fn sample_source(dst_px: vec2<u32>, dst_size: vec2<u32>, flags: u32, transform: u32, filter_mode: u32) -> vec4<f32> {
    let src_size_f = vec2<f32>(f32(max(u.src_and_dst_size.x, 1u)), f32(max(u.src_and_dst_size.y, 1u)));
    let dst_size_f = vec2<f32>(f32(max(dst_size.x, 1u)), f32(max(dst_size.y, 1u)));
    let inv_src = vec2<f32>(1.0) / src_size_f;
    let crop_min = vec2<f32>(f32(u.crop_rect.x), f32(u.crop_rect.y));
    let crop_sz = vec2<f32>(f32(max(u.crop_rect.z, 1u)), f32(max(u.crop_rect.w, 1u)));
    let crop_max = crop_min + crop_sz;
    let dst_uv = (vec2<f32>(f32(dst_px.x), f32(dst_px.y)) + vec2<f32>(0.5)) / dst_size_f;
    let src_uv = clamp(fused_inverse_transform_uv(dst_uv, transform), vec2<f32>(0.0), vec2<f32>(1.0));
    let src_pos = crop_min + src_uv * crop_sz;

    var raw: vec4<f32>;
    if (filter_mode == FUSED_FILTER_NEAREST_1TO1) {
        let max_coord = vec2<i32>(i32(max(u.crop_rect.x + u.crop_rect.z, 1u) - 1u), i32(max(u.crop_rect.y + u.crop_rect.w, 1u) - 1u));
        let min_coord = vec2<i32>(i32(u.crop_rect.x), i32(u.crop_rect.y));
        let ic = clamp(vec2<i32>(floor(src_pos)), min_coord, max_coord);
        raw = textureLoad(src_tex, ic, 0);
    } else if (filter_mode == FUSED_FILTER_AREA_DOWNSCALE) {
        let eff_dst = select(dst_size_f, vec2<f32>(dst_size_f.y, dst_size_f.x), transform_swaps_axes(transform));
        let footprint = crop_sz / max(eff_dst, vec2<f32>(1.0));
        raw = sample_area_downscale(src_pos, crop_min, crop_max, footprint, inv_src);
    } else {
        let safe_min = crop_min + vec2<f32>(0.5);
        let safe_max = max(crop_max - vec2<f32>(0.5), safe_min);
        let clamped_uv = clamp(src_pos, safe_min, safe_max) * inv_src;
        raw = textureSampleLevel(src_tex, src_sampler, clamped_uv, 0.0);
    }
    return sanitize_sample(raw, (flags & FUSED_FLAG_SRC_SWAP_RB) != 0u);
}

fn composite_cursor(dst_px: vec2<u32>, base_rgb: vec3<f32>, base_a: f32, flags: u32, linear_nits_space: bool) -> vec4<f32> {
    if ((flags & FUSED_FLAG_HAS_CURSOR) == 0u) {
        return vec4<f32>(base_rgb, base_a);
    }
    let cr = u.cursor_rect;
    let pf = vec2<f32>(f32(dst_px.x) + 0.5, f32(dst_px.y) + 0.5);
    let inside = cr.z > 0.0 && cr.w > 0.0
        && pf.x >= cr.x && pf.y >= cr.y
        && pf.x < cr.x + cr.z && pf.y < cr.y + cr.w;
    if (!inside) {
        return vec4<f32>(base_rgb, base_a);
    }
    let c_uv = clamp((pf - cr.xy) / max(cr.zw, vec2<f32>(1.0)), vec2<f32>(0.0), vec2<f32>(1.0));
    let c_raw = sanitize_sample(textureSampleLevel(cursor_tex, src_sampler, c_uv, 0.0), false);
    let c_a = clamp(c_raw.a, 0.0, 1.0);
    let c_rgb = max(c_raw.rgb, vec3<f32>(0.0));
    let premul = (flags & FUSED_FLAG_CURSOR_PREMULTIPLIED) != 0u;
    var src_rgb = c_rgb;
    if (linear_nits_space && (flags & FUSED_FLAG_CURSOR_SDR_TO_LINEAR) != 0u) {
        let straight = select(c_rgb, c_rgb / max(c_a, 1e-5), premul && c_a > 0.0);
        let lin = vec3<f32>(
            decode_srgb_piecewise_scalar(straight.r),
            decode_srgb_piecewise_scalar(straight.g),
            decode_srgb_piecewise_scalar(straight.b),
        );
        src_rgb = lin * max(u.hdr_params.x, 1.0) * c_a;
    } else if (!premul) {
        src_rgb = c_rgb * c_a;
    }
    let out_rgb = src_rgb + base_rgb * (1.0 - c_a);
    let out_a = c_a + base_a * (1.0 - c_a);
    return vec4<f32>(out_rgb, out_a);
}

fn eval_fused_pixel(dst_px: vec2<u32>, dst_size: vec2<u32>) -> vec4<f32> {
    let color_mode = u.modes.x;
    let filter_mode = u.modes.y;
    let flags = u.modes.z;
    let transform = u.modes.w;
    let src_pq10 = (flags & FUSED_FLAG_SRC_PQ10) != 0u;
    let has_cursor = (flags & FUSED_FLAG_HAS_CURSOR) != 0u;
    let dither_scale = u.hdr_params.w;
    let sdr_white = max(u.hdr_params.x, 1.0);
    let source_max = max(u.hdr_params.y, 0.0);
    let oetf_gamma = clamp(u.hdr_params.z, 1.0, 10.0);
    let frag_xy = vec2<f32>(f32(dst_px.x), f32(dst_px.y));

    let sampled = sample_source(dst_px, dst_size, flags, transform, filter_mode);
    var rgb = sampled.rgb;
    var alpha = clamp(sampled.a, 0.0, 1.0);

    if (color_mode == FUSED_COLOR_HDR_TO_SDR) {
        let lin_nits = select(
            max(rgb, vec3<f32>(0.0)),
            pq_to_linear_vec3(rgb) * PQ_MAX_NITS,
            src_pq10,
        );
        let mapped = bt2390_eetf_rgb(lin_nits, source_max, sdr_white);
        let lin_709 = bt2020_to_rec709_clamped(mapped / sdr_white);
        rgb = encode_sdr_oetf(lin_709, 1u, oetf_gamma);
        let blended = composite_cursor(dst_px, rgb, 1.0, flags, false);
        rgb = blended.rgb;
        alpha = 1.0;
        if (dither_scale > 0.0) {
            let d = clamp(rgb + vec3<f32>(spatial_tpdf(frag_xy) * dither_scale), vec3<f32>(0.0), vec3<f32>(1.0));
            rgb = select(d, rgb, (rgb <= vec3<f32>(0.0)) | (rgb >= vec3<f32>(1.0)));
        }
    } else if (color_mode == FUSED_COLOR_HDR_TO_PQ10) {
        var lin_nits = select(
            max(rgb, vec3<f32>(0.0)),
            pq_to_linear_vec3(rgb) * PQ_MAX_NITS,
            src_pq10,
        );
        let blended = composite_cursor(dst_px, lin_nits, 1.0, flags, true);
        lin_nits = blended.rgb;
        rgb = linear_to_pq_vec3(clamp(lin_nits, vec3<f32>(0.0), vec3<f32>(PQ_MAX_NITS)) / PQ_MAX_NITS);
        alpha = 1.0;
        if (dither_scale > 0.0) {
            let d = clamp(rgb + vec3<f32>(spatial_tpdf(frag_xy) * dither_scale), vec3<f32>(0.0), vec3<f32>(1.0));
            rgb = select(d, rgb, (rgb <= vec3<f32>(0.0)) | (rgb >= vec3<f32>(1.0)));
        }
    } else {
        if ((flags & FUSED_FLAG_ENCODE_SRGB) != 0u) {
            rgb = vec3<f32>(
                encode_srgb_piecewise_scalar(rgb.r),
                encode_srgb_piecewise_scalar(rgb.g),
                encode_srgb_piecewise_scalar(rgb.b),
            );
        }
        if (src_pq10 && has_cursor && (flags & FUSED_FLAG_CURSOR_SDR_TO_LINEAR) != 0u) {
            let lin_nits = pq_to_linear_vec3(rgb) * PQ_MAX_NITS;
            let blended = composite_cursor(dst_px, lin_nits, alpha, flags, true);
            rgb = linear_to_pq_vec3(clamp(blended.rgb, vec3<f32>(0.0), vec3<f32>(PQ_MAX_NITS)) / PQ_MAX_NITS);
            alpha = 1.0;
        } else {
            let blended = composite_cursor(dst_px, rgb, alpha, flags, false);
            rgb = blended.rgb;
            alpha = blended.a;
        }
    }

    if ((flags & FUSED_FLAG_FORCE_OPAQUE) != 0u) {
        alpha = 1.0;
    }
    if ((flags & FUSED_FLAG_SWAP_RB) != 0u) {
        rgb = rgb.bgr;
    }
    return vec4<f32>(rgb, alpha);
}

fn bt709_rgb_to_yuv_norm(rgb_in: vec3<f32>, full_range: bool, dither_pos: vec2<f32>, dither_scale: f32) -> vec3<f32> {
    let rgb = clamp(rgb_in, vec3<f32>(0.0), vec3<f32>(1.0));
    let y = dot(rgb, vec3<f32>(BT709_LUMA_R, BT709_LUMA_G, BT709_LUMA_B));
    let cb = (rgb.b - y) / BT709_CB_DIV;
    let cr = (rgb.r - y) / BT709_CR_DIV;
    var yuv: vec3<f32>;
    if (full_range) {
        yuv = vec3<f32>(y, cb + 0.5, cr + 0.5);
    } else {
        yuv = vec3<f32>(
            (16.0 + 219.0 * y) / 255.0,
            (128.0 + 224.0 * cb) / 255.0,
            (128.0 + 224.0 * cr) / 255.0,
        );
    }
    if (dither_scale > 0.0) {
        yuv = yuv + vec3<f32>(spatial_tpdf(dither_pos) * dither_scale);
    }
    return clamp(yuv, vec3<f32>(0.0), vec3<f32>(1.0));
}

fn bt2020_pq_to_p010_codes(pq_in: vec3<f32>) -> vec3<u32> {
    let pq = clamp(pq_in, vec3<f32>(0.0), vec3<f32>(1.0));
    let y = dot(pq, BT2020_LUMA);
    let cb = (pq.b - y) / BT2020_CB_DIV;
    let cr = (pq.r - y) / BT2020_CR_DIV;
    let y10 = u32(clamp(round(64.0 + 876.0 * y), 0.0, 1023.0));
    let cb10 = u32(clamp(round(512.0 + 896.0 * cb), 0.0, 1023.0));
    let cr10 = u32(clamp(round(512.0 + 896.0 * cr), 0.0, 1023.0));
    return vec3<u32>(y10 << 6u, cb10 << 6u, cr10 << 6u);
}

fn in_damage_rect(px: vec2<u32>, preserve: bool) -> bool {
    if (!preserve) {
        return true;
    }
    let d = u.damage_rect;
    return px.x >= d.x && px.y >= d.y && px.x < d.x + d.z && px.y < d.y + d.w;
}

@compute @workgroup_size(8, 8, 1)
fn cs_main(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dst_size = vec2<u32>(u.src_and_dst_size.z, u.src_and_dst_size.w);
    let base = gid.xy * vec2<u32>(2u, 2u);
    if (base.x >= dst_size.x || base.y >= dst_size.y) {
        return;
    }
    let preserve = (u.modes.z & FUSED_FLAG_PRESERVE_CONTENTS) != 0u;
    if (preserve) {
        let d = u.damage_rect;
        if (d.z == 0u || d.w == 0u
            || base.x + 2u <= d.x || base.x >= d.x + d.z
            || base.y + 2u <= d.y || base.y >= d.y + d.w) {
            return;
        }
    }

    let max_px = vec2<u32>(max(dst_size.x, 1u) - 1u, max(dst_size.y, 1u) - 1u);
    let c00 = min(base, max_px);
    let c10 = min(base + vec2<u32>(1u, 0u), max_px);
    let c01 = min(base + vec2<u32>(0u, 1u), max_px);
    let c11 = min(base + vec2<u32>(1u, 1u), max_px);

    let p00 = eval_fused_pixel(c00, dst_size);
    let p10 = eval_fused_pixel(c10, dst_size);
    let p01 = eval_fused_pixel(c01, dst_size);
    let p11 = eval_fused_pixel(c11, dst_size);

    store_quad(base, dst_size, preserve, p00, p10, p01, p11);
}
