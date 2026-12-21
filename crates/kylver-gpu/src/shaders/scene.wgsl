// SPDX-License-Identifier: MIT

// Single-pass kylver-gpu scene compositor shader.
//
// Renders both sampled textured quads (Wayland client DMA-BUFs, wl_shm buffers, single-pixel
// textures, direct-texture MemfdPanelHost panels, and offscreen Rune SSD overlays) and solid
// rounded rectangles (backdrop scrims, grow-pad strips) in a single pipeline.
//
// Alpha & Color Convention:
// - `solid_color` is straight RGBA `[r, g, b, a]` in `[0.0, 1.0]`. When `FLAG_SOLID_COLOR` is
//   set, the fragment shader premultiplies `rgb` by `a`.
// - Sampled textures default to premultiplied alpha (matching Wayland `wl_surface` and Rune
//   offscreen output). Set `FLAG_TEXTURE_IS_STRAIGHT_ALPHA` for un-premultiplied textures.
// - The pipeline blends with `wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING`.

const FLAG_SOLID_COLOR: u32 = 1u;
const FLAG_FORCE_OPAQUE: u32 = 2u;
const FLAG_SWAP_RB: u32 = 4u;
const FLAG_TEXTURE_IS_STRAIGHT_ALPHA: u32 = 8u;
const FLAG_CLIP_RECT: u32 = 16u;

struct QuadUniforms {
    // NDC basis vector along logical +X (`d_ndc / d_logical_x`).
    ndc_x_axis: vec2<f32>,
    // NDC basis vector along logical +Y (`d_ndc / d_logical_y`).
    ndc_y_axis: vec2<f32>,
    // NDC coordinate corresponding to logical origin `(0, 0)`.
    ndc_origin: vec2<f32>,
    // Top-left origin of the unscaled, unrotated logical window rect in output-local logical px.
    rect_origin: vec2<f32>,
    // Unscaled logical window rect size in pixels `(width, height)`.
    rect_size: vec2<f32>,
    // Transform anchor in window-local logical pixels `(rect_size * pose.anchor)`.
    anchor_px: vec2<f32>,
    // Uniform visual scale applied around `anchor_px`.
    scale: f32,
    // Clockwise rotation in radians in logical space (+X right, +Y down).
    rotation: f32,
    // Rounded-rectangle corner radius in window-local logical pixels (`0.0` = sharp corners).
    corner_radius_px: f32,
    // Effective quad opacity in `[0.0, 1.0]`.
    opacity: f32,
    // Normalized UV source crop origin `(u0, v0)`.
    uv_origin: vec2<f32>,
    // Normalized UV source crop extent `(du, dv)`.
    uv_size: vec2<f32>,
    // Straight RGBA fill color used when `FLAG_SOLID_COLOR` is set.
    solid_color: vec4<f32>,
    // Output fractional scale factor (`scale_120 / 120.0`, e.g. `1.0`, `1.25`, `1.5`, `2.0`).
    output_scale: f32,
    // Bitmask of `FLAG_*` constants.
    flags: u32,
    // Corner radius of `clip_rect` in unscaled logical pixels (used when `FLAG_CLIP_RECT` is set).
    clip_corner_radius_px: f32,
    _pad0: u32,
    // Optional rounded clip rect `[local_x, local_y, width, height]` in quad-local unscaled
    // logical pixels (origin relative to `rect_origin`, active when `FLAG_CLIP_RECT` is set).
    clip_rect: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u: QuadUniforms;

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
    // Procedural 4-vertex TriangleStrip quad:
    // 0 -> (0, 0), 1 -> (1, 0), 2 -> (0, 1), 3 -> (1, 1)
    let unit = vec2<f32>(
        f32(vertex_index & 1u),
        f32((vertex_index >> 1u) & 1u),
    );

    let non_axis_aligned = abs(sin(2.0 * u.rotation)) > 1e-4;
    let px_scale = max(u.scale * u.output_scale, 0.0001);
    let pad_local = select(0.0, 1.0 / px_scale, non_axis_aligned);
    let local_pos = mix(
        vec2<f32>(-pad_local, -pad_local),
        u.rect_size + vec2<f32>(pad_local, pad_local),
        unit,
    );

    // Full 2D WindowPose affine transform around `anchor_px`:
    // Inverse matches `kylver_core::WindowPose::hit_test_local` and
    // `kylver_ssd::inverse_transform_point`.
    let rel = (local_pos - u.anchor_px) * u.scale;
    let c = cos(u.rotation);
    let s = sin(u.rotation);
    let rotated = vec2<f32>(
        rel.x * c - rel.y * s,
        rel.x * s + rel.y * c,
    );
    let logical_pos = u.rect_origin + u.anchor_px + rotated;

    // Project output-local logical coordinates directly into physical NDC across all 8
    // `OutputTransform` orientations and arbitrary fractional `output_scale` in 2 FMAs.
    let ndc = u.ndc_origin + logical_pos.x * u.ndc_x_axis + logical_pos.y * u.ndc_y_axis;

    let safe_size = max(u.rect_size, vec2<f32>(1e-4, 1e-4));
    var out: VertexOut;
    out.clip_pos = vec4<f32>(ndc, 0.0, 1.0);
    out.local_pos = local_pos;
    out.uv = select(
        u.uv_origin + unit * u.uv_size,
        u.uv_origin + (local_pos / safe_size) * u.uv_size,
        non_axis_aligned,
    );
    return out;
}

// Analytical signed distance function for an axis-aligned rounded box centered at the origin.
// Negative inside, zero on boundary, positive outside (in window-local logical pixels).
fn sd_rounded_box(p: vec2<f32>, half_size: vec2<f32>, radius: f32) -> f32 {
    let q = abs(p) - half_size + vec2<f32>(radius, radius);
    return length(max(q, vec2<f32>(0.0, 0.0))) + min(max(q.x, q.y), 0.0) - radius;
}

fn decode_texture_tap(raw: vec4<f32>) -> vec4<f32> {
    var color = raw;
    if ((u.flags & FLAG_SWAP_RB) != 0u) {
        color = vec4<f32>(color.b, color.g, color.r, color.a);
    }
    if ((u.flags & FLAG_FORCE_OPAQUE) != 0u) {
        color.a = 1.0;
    } else if ((u.flags & FLAG_TEXTURE_IS_STRAIGHT_ALPHA) != 0u) {
        color = vec4<f32>(color.rgb * color.a, color.a);
    }
    return color;
}

fn sample_filtered(
    uv: vec2<f32>,
    duv_dx: vec2<f32>,
    duv_dy: vec2<f32>,
    tex_size: vec2<f32>,
    footprint: f32,
) -> vec4<f32> {
    let uv_min = min(u.uv_origin, u.uv_origin + u.uv_size);
    let uv_max = max(u.uv_origin, u.uv_origin + u.uv_size);
    let tex_half = vec2<f32>(0.5) / max(tex_size, vec2<f32>(1.0));
    let uv_mid = 0.5 * (uv_min + uv_max);
    let clamp_min = min(uv_min + tex_half, uv_mid);
    let clamp_max = max(uv_max - tex_half, uv_mid);

    if (footprint <= 1.25) {
        return decode_texture_tap(
            textureSampleLevel(src_tex, src_sampler, clamp(uv, clamp_min, clamp_max), 0.0),
        );
    }

    if (footprint > 2.25) {
        let step = 1.0 / 3.0;
        var acc = vec4<f32>(0.0);
        for (var oy = -1; oy <= 1; oy = oy + 1) {
            for (var ox = -1; ox <= 1; ox = ox + 1) {
                let off = duv_dx * (f32(ox) * step) + duv_dy * (f32(oy) * step);
                let tap_uv = clamp(uv + off, clamp_min, clamp_max);
                acc = acc + decode_texture_tap(
                    textureSampleLevel(src_tex, src_sampler, tap_uv, 0.0),
                );
            }
        }
        return acc * (1.0 / 9.0);
    }

    let o0 = duv_dx * -0.375 + duv_dy * -0.125;
    let o1 = duv_dx * 0.125 + duv_dy * -0.375;
    let o2 = duv_dx * 0.375 + duv_dy * 0.125;
    let o3 = duv_dx * -0.125 + duv_dy * 0.375;
    let s0 = decode_texture_tap(textureSampleLevel(src_tex, src_sampler, clamp(uv + o0, clamp_min, clamp_max), 0.0));
    let s1 = decode_texture_tap(textureSampleLevel(src_tex, src_sampler, clamp(uv + o1, clamp_min, clamp_max), 0.0));
    let s2 = decode_texture_tap(textureSampleLevel(src_tex, src_sampler, clamp(uv + o2, clamp_min, clamp_max), 0.0));
    let s3 = decode_texture_tap(textureSampleLevel(src_tex, src_sampler, clamp(uv + o3, clamp_min, clamp_max), 0.0));
    return (s0 + s1 + s2 + s3) * 0.25;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    // Compute derivatives in uniform control flow before branching.
    let tex_size = vec2<f32>(textureDimensions(src_tex));
    let duv_dx = dpdx(in.uv);
    let duv_dy = dpdy(in.uv);
    let footprint = max(length(duv_dx * tex_size), length(duv_dy * tex_size));

    var color: vec4<f32>;
    if ((u.flags & FLAG_SOLID_COLOR) != 0u) {
        let a = clamp(u.solid_color.a, 0.0, 1.0);
        color = vec4<f32>(u.solid_color.rgb * a, a);
    } else {
        color = sample_filtered(in.uv, duv_dx, duv_dy, tex_size, footprint);
    }

    let px_scale = max(u.scale * u.output_scale, 0.0001);

    var coverage = 1.0;
    let max_r = 0.5 * min(u.rect_size.x, u.rect_size.y);
    let r = clamp(u.corner_radius_px, 0.0, max_r);
    let needs_edge_aa = r > 0.0 || abs(sin(2.0 * u.rotation)) > 1e-4;
    if (needs_edge_aa) {
        let half_size = 0.5 * u.rect_size;
        let p = in.local_pos - half_size;
        let d_local = sd_rounded_box(p, half_size, r);
        // Scale SDF distance into physical output pixels so the 1px AA transition band stays
        // razor-sharp across both window zoom (`u.scale`) and fractional HiDPI (`u.output_scale`).
        let d_screen = d_local * px_scale;
        coverage = 1.0 - smoothstep(-0.5, 0.5, d_screen);
    }

    if ((u.flags & FLAG_CLIP_RECT) != 0u) {
        let clip_size = max(u.clip_rect.zw, vec2<f32>(0.0, 0.0));
        let clip_half = 0.5 * clip_size;
        let clip_center = u.clip_rect.xy + clip_half;
        let clip_max_r = 0.5 * min(clip_size.x, clip_size.y);
        let clip_r = clamp(u.clip_corner_radius_px, 0.0, clip_max_r);
        let d_clip_local = sd_rounded_box(in.local_pos - clip_center, clip_half, clip_r);
        let d_clip_screen = d_clip_local * px_scale;
        let clip_coverage = 1.0 - smoothstep(-0.5, 0.5, d_clip_screen);
        coverage = min(coverage, clip_coverage);
    }

    let alpha_scale = clamp(u.opacity, 0.0, 1.0) * coverage;
    if (alpha_scale <= 0.0) {
        discard;
    }

    return color * alpha_scale;
}
