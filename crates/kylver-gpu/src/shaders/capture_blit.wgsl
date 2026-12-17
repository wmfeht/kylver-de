// SPDX-License-Identifier: MIT

// Zero-copy GPU-to-DMA-BUF capture blit shader.
//
// Copies a validated pixel crop rectangle from a composited 2D scene texture into a
// destination capture render target in a single fullscreen pass, supporting optional
// red/blue channel swizzle, opaque alpha forcing (for XRGB8888 / XBGR8888 targets),
// and linear-to-sRGB encoding when the source texture uses an sRGB format while the
// destination DMA-BUF uses UNORM storage.

const FLAG_SWAP_RB: u32 = 1u;
const FLAG_FORCE_OPAQUE: u32 = 2u;
const FLAG_ENCODE_SRGB: u32 = 4u;

struct CaptureBlitUniforms {
    // Crop origin `(x, y)` in source texture texels.
    crop_origin: vec2<u32>,
    // Source texture dimensions `(width, height)` in texels (defensive clamping).
    src_size: vec2<u32>,
    // Bitmask of `FLAG_*` constants.
    flags: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
};

@group(0) @binding(0)
var<uniform> u: CaptureBlitUniforms;

@group(0) @binding(1)
var src_tex: texture_2d<f32>;

@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> @builtin(position) vec4<f32> {
    // Oversized fullscreen triangle covering NDC `[-1, 1] x [-1, 1]` in 3 vertices:
    // 0 -> (-1, -1), 1 -> (3, -1), 2 -> (-1, 3).
    let x = f32((vertex_index & 1u) << 2u) - 1.0;
    let y = f32((vertex_index & 2u) << 1u) - 1.0;
    return vec4<f32>(x, y, 0.0, 1.0);
}

fn linear_channel_to_srgb(c: f32) -> f32 {
    let clamped = clamp(c, 0.0, 1.0);
    if (clamped <= 0.0031308) {
        return clamped * 12.92;
    }
    return 1.055 * pow(clamped, 1.0 / 2.4) - 0.055;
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

    if ((u.flags & FLAG_ENCODE_SRGB) != 0u) {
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
