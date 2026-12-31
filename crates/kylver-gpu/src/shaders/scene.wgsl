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
const FLAG_EDGE_AA: u32 = 32u;
const FLAG_SCREEN_SPACE_UV: u32 = 64u;

struct QuadUniforms {
    // Homogeneous clip X row in `xyz`; `w` holds horizontal AA pad in local pixels.
    clip_row0: vec4<f32>,
    // Homogeneous clip Y row in `xyz`; `w` holds vertical AA pad in local pixels.
    clip_row1: vec4<f32>,
    // Homogeneous clip W row in `xyz`; `w` holds fixed SDF scale (`0.0` = derivative AA).
    clip_row2: vec4<f32>,
    // Unscaled logical window rect size in pixels `(width, height)`.
    rect_size: vec2<f32>,
    // Effective quad opacity in `[0.0, 1.0]`.
    opacity: f32,
    // Output fractional scale factor (`scale_120 / 120.0`, e.g. `1.0`, `1.25`, `1.5`, `2.0`).
    output_scale: f32,
    // Normalized UV source crop origin `(u0, v0)`.
    uv_origin: vec2<f32>,
    // Normalized UV source crop extent `(du, dv)`.
    uv_size: vec2<f32>,
    // Straight RGBA fill color used when `FLAG_SOLID_COLOR` is set.
    solid_color: vec4<f32>,
    // Per-corner radii `[tl, tr, br, bl]` in window-local logical pixels.
    corner_radii_px: vec4<f32>,
    // Optional rounded clip rect `[local_x, local_y, width, height]` in quad-local unscaled
    // logical pixels (origin relative to `rect_origin`, active when `FLAG_CLIP_RECT` is set).
    clip_rect: vec4<f32>,
    // Per-corner radii `[tl, tr, br, bl]` of `clip_rect` in unscaled logical pixels.
    clip_corner_radii_px: vec4<f32>,
    // Bitmask of `FLAG_*` constants.
    flags: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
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

    let pad = vec2<f32>(u.clip_row0.w, u.clip_row1.w);
    let has_pad = pad.x > 0.0 || pad.y > 0.0;
    let local_pos = mix(-pad, u.rect_size + pad, unit);

    let hp = vec3<f32>(local_pos, 1.0);
    let cx = dot(u.clip_row0.xyz, hp);
    let cy = dot(u.clip_row1.xyz, hp);
    let cw = max(dot(u.clip_row2.xyz, hp), 0.01);

    let safe_size = max(u.rect_size, vec2<f32>(1e-4, 1e-4));
    var out: VertexOut;
    out.clip_pos = vec4<f32>(cx, cy, 0.0, cw);
    out.local_pos = local_pos;
    out.uv = select(
        u.uv_origin + unit * u.uv_size,
        u.uv_origin + (local_pos / safe_size) * u.uv_size,
        has_pad,
    );
    return out;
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

fn select_corner_radius(p: vec2<f32>, radii: vec4<f32>) -> f32 {
    let top = select(radii.x, radii.y, p.x >= 0.0);
    let bottom = select(radii.w, radii.z, p.x >= 0.0);
    return select(top, bottom, p.y >= 0.0);
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    // Compute derivatives in uniform control flow before branching.
    let tex_size = vec2<f32>(textureDimensions(src_tex));
    let sample_uv = select(
        in.uv,
        screen_space_uv(in.clip_pos.xy, u.solid_color.xy, u._pad0),
        (u.flags & FLAG_SCREEN_SPACE_UV) != 0u,
    );
    let duv_dx = dpdx(sample_uv);
    let duv_dy = dpdy(sample_uv);
    let dpos_dx = dpdx(in.local_pos);
    let dpos_dy = dpdy(in.local_pos);
    let footprint = max(length(duv_dx * tex_size), length(duv_dy * tex_size));

    var color: vec4<f32>;
    if ((u.flags & FLAG_SOLID_COLOR) != 0u) {
        let a = clamp(u.solid_color.a, 0.0, 1.0);
        color = vec4<f32>(u.solid_color.rgb * a, a);
    } else {
        color = sample_filtered(sample_uv, duv_dx, duv_dy, tex_size, footprint);
    }

    let aa_scale = u.clip_row2.w;

    var coverage = 1.0;
    let max_r = 0.5 * min(u.rect_size.x, u.rect_size.y);
    let max_corner = max(
        max(u.corner_radii_px.x, u.corner_radii_px.y),
        max(u.corner_radii_px.z, u.corner_radii_px.w),
    );
    let needs_edge_aa = max_corner > 0.0 || (u.flags & FLAG_EDGE_AA) != 0u;
    if (needs_edge_aa) {
        let half_size = 0.5 * u.rect_size;
        let p = in.local_pos - half_size;
        let r = clamp(select_corner_radius(p, u.corner_radii_px), 0.0, max_r);
        let d_screen = sd_rounded_box_screen(p, half_size, r, dpos_dx, dpos_dy, aa_scale);
        coverage = 1.0 - smoothstep(-0.5, 0.5, d_screen);
    }

    if ((u.flags & FLAG_CLIP_RECT) != 0u) {
        let clip_size = max(u.clip_rect.zw, vec2<f32>(0.0, 0.0));
        let clip_half = 0.5 * clip_size;
        let clip_center = u.clip_rect.xy + clip_half;
        let clip_p = in.local_pos - clip_center;
        let clip_max_r = 0.5 * min(clip_size.x, clip_size.y);
        let clip_r = clamp(select_corner_radius(clip_p, u.clip_corner_radii_px), 0.0, clip_max_r);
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

    let alpha_scale = clamp(u.opacity, 0.0, 1.0) * coverage;
    if (alpha_scale <= 0.0) {
        discard;
    }

    return color * alpha_scale;
}
