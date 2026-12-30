// SPDX-License-Identifier: MIT

// Zero-copy GPU-to-DMA-BUF capture blit shader.
//
// Copies a validated pixel crop rectangle from a composited 2D scene texture into a
// destination capture render target in a single fullscreen pass, supporting optional
// red/blue channel swizzle, opaque alpha forcing (for XRGB8888 / XBGR8888 / XB30 / XB4H),
// linear-to-sRGB encoding for *Srgb -> *Unorm SDR blits, HDR -> SDR BT.2390 tone mapping with
// inverse-matched SDR OETF, HDR -> ST 2084 PQ10 encoding, and PQ10 source decoding/passthrough.

const FLAG_SWAP_RB: u32 = 1u;
const FLAG_FORCE_OPAQUE: u32 = 2u;
const FLAG_ENCODE_SRGB: u32 = 4u;
const FLAG_HDR_TO_SDR_TONEMAP: u32 = 8u;
const FLAG_HDR_TO_PQ10: u32 = 16u;
const FLAG_SRC_PQ10: u32 = 32u;
const FLAG_SRC_SWAP_RB: u32 = 64u;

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

@fragment
fn fs_main(@builtin(position) frag_pos: vec4<f32>) -> @location(0) vec4<f32> {
    let max_coord = vec2<u32>(
        max(u.src_size.x, 1u) - 1u,
        max(u.src_size.y, 1u) - 1u,
    );
    let dst_px = vec2<u32>(u32(max(frag_pos.x, 0.0)), u32(max(frag_pos.y, 0.0)));
    let src_px = min(u.crop_origin + dst_px, max_coord);
    var color = textureLoad(src_tex, vec2<i32>(src_px), 0);

    if ((u.flags & FLAG_SRC_SWAP_RB) != 0u) {
        color = vec4<f32>(color.b, color.g, color.r, color.a);
    }

    if ((u.flags & (FLAG_HDR_TO_SDR_TONEMAP | FLAG_HDR_TO_PQ10 | FLAG_SRC_PQ10)) != 0u) {
        let bits = bitcast<vec4<u32>>(color);
        let non_finite = (bits & vec4<u32>(0x7f800000u)) == vec4<u32>(0x7f800000u);
        color = select(color, vec4<f32>(0.0), non_finite);
        let a = clamp(color.a, 0.0, 1.0);
        var straight = select(color.rgb, select(vec3<f32>(0.0), color.rgb / max(a, 1e-5), a > 1e-5), a < 1.0);
        straight = max(straight, vec3<f32>(0.0));

        let src_is_pq10 = (u.flags & FLAG_SRC_PQ10) != 0u;
        if (src_is_pq10 && (u.flags & FLAG_HDR_TO_PQ10) != 0u) {
            color = vec4<f32>(clamp(straight, vec3<f32>(0.0), vec3<f32>(1.0)) * a, a);
        } else {
            if (src_is_pq10) {
                straight = pq_to_linear_vec3(straight) * PQ_MAX_NITS;
            }
            if ((u.flags & FLAG_HDR_TO_SDR_TONEMAP) != 0u) {
                let sdr_white = max(u.hdr_params.x, 1.0);
                let source_max = max(u.hdr_params.y, 0.0);
                let mapped = bt2390_eetf_rgb(straight, source_max, sdr_white);
                let lin_709 = bt2020_to_rec709_clamped(mapped / sdr_white);
                let encoded = encode_sdr_oetf(lin_709, u.sdr_oetf_mode, u.hdr_params.z);
                color = vec4<f32>(clamp(encoded, vec3<f32>(0.0), vec3<f32>(1.0)) * a, a);
            } else if ((u.flags & FLAG_HDR_TO_PQ10) != 0u) {
                let pq = linear_to_pq_vec3(clamp(straight, vec3<f32>(0.0), vec3<f32>(PQ_MAX_NITS)) / PQ_MAX_NITS);
                color = vec4<f32>(pq * a, a);
            } else {
                color = vec4<f32>(straight * a, a);
            }
        }
    } else if ((u.flags & FLAG_ENCODE_SRGB) != 0u) {
        color = vec4<f32>(
            encode_srgb_piecewise_scalar(color.r),
            encode_srgb_piecewise_scalar(color.g),
            encode_srgb_piecewise_scalar(color.b),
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
