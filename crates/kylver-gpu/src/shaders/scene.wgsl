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

    let local_pos = unit * u.rect_size;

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

    var out: VertexOut;
    out.clip_pos = vec4<f32>(ndc, 0.0, 1.0);
    out.local_pos = local_pos;
    out.uv = u.uv_origin + unit * u.uv_size;
    return out;
}

// Analytical signed distance function for an axis-aligned rounded box centered at the origin.
// Negative inside, zero on boundary, positive outside (in window-local logical pixels).
fn sd_rounded_box(p: vec2<f32>, half_size: vec2<f32>, radius: f32) -> f32 {
    let q = abs(p) - half_size + vec2<f32>(radius, radius);
    return length(max(q, vec2<f32>(0.0, 0.0))) + min(max(q.x, q.y), 0.0) - radius;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    // Sample unconditionally in uniform control flow (solid draws bind a 1x1 white dummy texture).
    let sampled = textureSample(src_tex, src_sampler, in.uv);

    var color: vec4<f32>;
    if ((u.flags & FLAG_SOLID_COLOR) != 0u) {
        let a = clamp(u.solid_color.a, 0.0, 1.0);
        color = vec4<f32>(u.solid_color.rgb * a, a);
    } else {
        color = sampled;
        if ((u.flags & FLAG_SWAP_RB) != 0u) {
            color = vec4<f32>(color.b, color.g, color.r, color.a);
        }
        if ((u.flags & FLAG_FORCE_OPAQUE) != 0u) {
            color.a = 1.0;
        } else if ((u.flags & FLAG_TEXTURE_IS_STRAIGHT_ALPHA) != 0u) {
            color = vec4<f32>(color.rgb * color.a, color.a);
        }
    }

    let px_scale = max(u.scale * u.output_scale, 0.0001);

    var coverage = 1.0;
    let max_r = 0.5 * min(u.rect_size.x, u.rect_size.y);
    let r = clamp(u.corner_radius_px, 0.0, max_r);
    if (r > 0.0) {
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
