// SPDX-License-Identifier: MIT

// Anisotropic brushed metal window border and SSD header background shader with hybrid
// wallpaper lighting (local screen-space reflections + global wallpaper dome irradiance).
//
// Shares the 256-byte dynamic uniform slab (`@group(0) @binding(0)`) and 2D texture bind group
// (`@group(1) @binding(0..1)`) with `scene.wgsl`.

const FLAG_PLATE_MODE: u32 = 1u;
const FLAG_HAS_ENV: u32 = 2u;
const FLAG_ENV_LINEAR_BT2020: u32 = 4u;
const FLAG_ENV_IS_SRGB_TEX: u32 = 8u;
const FLAG_OUTPUT_HDR: u32 = 16u;
const FLAG_TARGET_SRGB: u32 = 32u;
const FLAG_IS_LIGHT: u32 = 64u;
const FLAG_FOCUSED: u32 = 128u;
const FLAG_CLIP_RECT: u32 = 256u;
const FLAG_EDGE_AA: u32 = 512u;

const REC709_LUMA: vec3<f32> = vec3<f32>(0.2126, 0.7152, 0.0722);
const BT2020_LUMA: vec3<f32> = vec3<f32>(0.2627, 0.6780, 0.0593);
const REC709_TO_BT2020_R0: vec3<f32> = vec3<f32>(0.6274040, 0.3292820, 0.0433136);
const REC709_TO_BT2020_R1: vec3<f32> = vec3<f32>(0.0690970, 0.9195400, 0.0113612);
const REC709_TO_BT2020_R2: vec3<f32> = vec3<f32>(0.0163916, 0.0880132, 0.8955950);

struct BrushedMetalUniforms {
    clip_row0: vec4<f32>,
    clip_row1: vec4<f32>,
    clip_row2: vec4<f32>,
    rect_size: vec2<f32>,
    opacity: f32,
    output_scale: f32,
    radii: vec4<f32>,
    widths: vec4<f32>,
    base_color: vec4<f32>,
    accent_color: vec4<f32>,
    screen_meta: vec4<f32>,
    metal_params: vec4<f32>,
    clip_rect: vec4<f32>,
    flags: u32,
    transform_code: u32,
    clip_corner_radius: f32,
    _pad0: u32,
    _pad1: vec4<f32>,
    _pad2: vec4<f32>,
    _pad3: vec4<f32>,
    _pad4: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u: BrushedMetalUniforms;

@group(1) @binding(0)
var env_tex: texture_2d<f32>;

@group(1) @binding(1)
var env_sampler: sampler;

struct VertexOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) local_pos: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32) -> VertexOut {
    let unit = vec2<f32>(
        f32(vertex_index & 1u),
        f32((vertex_index >> 1u) & 1u),
    );
    let pad = vec2<f32>(u.clip_row0.w, u.clip_row1.w);
    let local_pos = mix(-pad, u.rect_size + pad, unit);
    let hp = vec3<f32>(local_pos, 1.0);
    let cx = dot(u.clip_row0.xyz, hp);
    let cy = dot(u.clip_row1.xyz, hp);
    let cw = max(dot(u.clip_row2.xyz, hp), 0.01);

    var out: VertexOut;
    out.clip_pos = vec4<f32>(cx, cy, 0.0, cw);
    out.local_pos = local_pos;
    return out;
}

fn srgb_to_linear_scalar(c_in: f32) -> f32 {
    let c = clamp(c_in, 0.0, 1.0);
    let low = c / 12.92;
    let high = pow((c + 0.055) / 1.055, 2.4);
    return select(high, low, c <= 0.04045);
}

fn srgb_to_linear(rgb: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        srgb_to_linear_scalar(rgb.r),
        srgb_to_linear_scalar(rgb.g),
        srgb_to_linear_scalar(rgb.b),
    );
}

fn linear_to_srgb_scalar(c_in: f32) -> f32 {
    let c = clamp(c_in, 0.0, 1.0);
    let low = c * 12.92;
    let high = 1.055 * pow(max(c, 1e-30), 1.0 / 2.4) - 0.055;
    return select(high, low, c <= 0.0031308);
}

fn linear_to_srgb(rgb: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        linear_to_srgb_scalar(rgb.r),
        linear_to_srgb_scalar(rgb.g),
        linear_to_srgb_scalar(rgb.b),
    );
}

fn rec709_to_bt2020(rgb: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        dot(REC709_TO_BT2020_R0, rgb),
        dot(REC709_TO_BT2020_R1, rgb),
        dot(REC709_TO_BT2020_R2, rgb),
    );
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

fn sd_rounded(p: vec2<f32>, half: vec2<f32>, radii: vec4<f32>) -> f32 {
    let r_top = select(radii.x, radii.y, p.x > 0.0);
    let r_bot = select(radii.w, radii.z, p.x > 0.0);
    let r_signed = select(r_top, r_bot, p.y > 0.0);
    let r = min(abs(r_signed), min(half.x, half.y));
    let q = abs(p) - half + vec2<f32>(r);
    if (r_signed < 0.0 && r > 0.0) {
        let m = max(q, vec2<f32>(0.0)) / max(r, 1e-4);
        let lp = pow(pow(m.x, 3.2) + pow(m.y, 3.2), 1.0 / 3.2) * r;
        return min(max(q.x, q.y), 0.0) + lp - r;
    }
    return min(max(q.x, q.y), 0.0) + length(max(q, vec2<f32>(0.0))) - r;
}

fn sd_rounded_grad(p: vec2<f32>, half: vec2<f32>, radii: vec4<f32>) -> vec2<f32> {
    let e = 0.5;
    let gx = sd_rounded(p + vec2<f32>(e, 0.0), half, radii)
        - sd_rounded(p - vec2<f32>(e, 0.0), half, radii);
    let gy = sd_rounded(p + vec2<f32>(0.0, e), half, radii)
        - sd_rounded(p - vec2<f32>(0.0, e), half, radii);
    let len = length(vec2<f32>(gx, gy));
    return select(vec2<f32>(0.0, -1.0), vec2<f32>(gx, gy) / len, len > 1e-4);
}

fn to_screen_dist(
    d_local: f32,
    grad_local: vec2<f32>,
    dpos_dx: vec2<f32>,
    dpos_dy: vec2<f32>,
    fixed_scale: f32,
) -> f32 {
    if (fixed_scale > 0.0) {
        return d_local * fixed_scale;
    }
    let dd = vec2<f32>(dot(grad_local, dpos_dx), dot(grad_local, dpos_dy));
    return d_local / max(length(dd), 1e-5);
}

fn hash21(p_in: vec2<f32>) -> f32 {
    var p = fract(p_in * vec2<f32>(123.34, 456.21));
    p = p + vec2<f32>(dot(p, p + vec2<f32>(45.32)));
    return fract(p.x * p.y);
}

fn value_noise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let s = f * f * (3.0 - 2.0 * f);
    let a = hash21(i);
    let b = hash21(i + vec2<f32>(1.0, 0.0));
    let c = hash21(i + vec2<f32>(0.0, 1.0));
    let d = hash21(i + vec2<f32>(1.0, 1.0));
    return mix(mix(a, b, s.x), mix(c, d, s.x), s.y);
}

// Multi-octave horizontal brushed grain: returns vec2(signed_streak, fine_micro_groove).
fn brushed_grain(pos: vec2<f32>) -> vec2<f32> {
    let long_a = value_noise(vec2<f32>(pos.x * 0.024, pos.y * 1.35));
    let long_b = value_noise(vec2<f32>(pos.x * 0.068 + 19.3, pos.y * 2.45 + 7.1));
    let micro = value_noise(vec2<f32>(pos.x * 0.16 + 41.7, pos.y * 4.2 + 13.5));
    let streak = (long_a * 0.58 + long_b * 0.42) * 2.0 - 1.0;
    let groove = micro * 2.0 - 1.0;
    return vec2<f32>(streak, groove);
}

fn decode_env_rgb(raw: vec3<f32>, sdr_white_nits: f32) -> vec3<f32> {
    let safe = max(raw, vec3<f32>(0.0));
    if ((u.flags & FLAG_ENV_LINEAR_BT2020) != 0u) {
        // Normalize linear BT.2020 nits relative to SDR white so specular scaling is consistent.
        return safe / max(sdr_white_nits, 80.0);
    }
    var lin = safe;
    if ((u.flags & FLAG_ENV_IS_SRGB_TEX) != 0u) {
        lin = srgb_to_linear(safe);
    }
    if ((u.flags & FLAG_OUTPUT_HDR) != 0u) {
        return rec709_to_bt2020(lin);
    }
    return lin;
}

fn sample_env(uv: vec2<f32>, sdr_white_nits: f32) -> vec3<f32> {
    let clamped = clamp(uv, vec2<f32>(0.01, 0.01), vec2<f32>(0.99, 0.99));
    let raw = textureSampleLevel(env_tex, env_sampler, clamped, 0.0).rgb;
    return decode_env_rgb(raw, sdr_white_nits);
}

fn studio_fallback_env(r: vec3<f32>, screen_uv: vec2<f32>, is_light: bool) -> vec3<f32> {
    let key_dir = normalize(vec3<f32>(-0.32, -0.78, 0.54));
    let rim_dir = normalize(vec3<f32>(0.62, 0.35, 0.70));
    let key = pow(max(dot(r, key_dir), 0.0), 4.0);
    let rim = pow(max(dot(r, rim_dir), 0.0), 6.0);
    let band = exp(-pow((r.y + 0.25 + (screen_uv.x - 0.5) * 0.22) * 2.8, 2.0));
    let base_amb = select(0.16, 0.42, is_light);
    let key_tint = vec3<f32>(1.04, 1.02, 0.98);
    let rim_tint = vec3<f32>(0.88, 0.95, 1.06);
    return vec3<f32>(base_amb) + key_tint * (key * 0.75 + band * 0.48) + rim_tint * (rim * 0.42);
}

fn luma_working(rgb: vec3<f32>) -> f32 {
    let w = select(REC709_LUMA, BT2020_LUMA, (u.flags & FLAG_OUTPUT_HDR) != 0u);
    return max(dot(rgb, w), 0.0);
}

struct EnvLighting {
    specular: vec3<f32>,
    ambient: vec3<f32>,
};

fn sample_hybrid_lighting(
    n: vec3<f32>,
    screen_uv: vec2<f32>,
    grain: vec2<f32>,
    sdr_white_nits: f32,
    is_light: bool,
) -> EnvLighting {
    // View vector points out of the screen (+Z), so reflected vector R = reflect(-V, N).
    let r = normalize(vec3<f32>(2.0 * n.z * n.x, 2.0 * n.z * n.y, 2.0 * n.z * n.z - 1.0));
    if ((u.flags & FLAG_HAS_ENV) == 0u) {
        let studio = studio_fallback_env(r, screen_uv, is_light);
        let amb = vec3<f32>(select(0.24, 0.56, is_light));
        return EnvLighting(studio, amb);
    }

    // Anisotropic spread perpendicular to horizontal brush lines (along Y) with gentle X shimmer.
    let aniso_y = 0.055 + 0.025 * abs(grain.x);
    let aniso_x = 0.012 * grain.y;

    // 1. Local screen-space reflection: highlights slide smoothly across bright wallpaper regions.
    let local_center = screen_uv + vec2<f32>(r.x * 0.10 + aniso_x, r.y * 0.13);
    let local_s0 = sample_env(local_center, sdr_white_nits);
    let local_s1 = sample_env(local_center + vec2<f32>(0.0, aniso_y), sdr_white_nits);
    let local_s2 = sample_env(local_center - vec2<f32>(0.0, aniso_y), sdr_white_nits);
    let local_spec = local_s0 * 0.50 + (local_s1 + local_s2) * 0.25;

    // 2. Global wallpaper dome reflection: windows in dark corners still catch bright sky/lights.
    let dome_center = vec2<f32>(
        0.5 + r.x * 0.44 + (screen_uv.x - 0.5) * 0.18 + aniso_x,
        0.5 + r.y * 0.44 + (screen_uv.y - 0.5) * 0.18,
    );
    let dome_s0 = sample_env(dome_center, sdr_white_nits);
    let dome_s1 = sample_env(dome_center + vec2<f32>(0.0, aniso_y * 1.7), sdr_white_nits);
    let dome_s2 = sample_env(dome_center - vec2<f32>(0.0, aniso_y * 1.7), sdr_white_nits);
    let dome_spec = dome_s0 * 0.48 + (dome_s1 + dome_s2) * 0.26;

    // Hybrid blend: 55% local screen-space, 45% global wallpaper dome.
    let hybrid_spec = mix(dome_spec, local_spec, 0.55);

    // Broad ambient irradiance (upper-center wallpaper + local behind-window).
    let global_amb = (
        sample_env(vec2<f32>(0.30, 0.30), sdr_white_nits)
        + sample_env(vec2<f32>(0.70, 0.30), sdr_white_nits)
        + sample_env(vec2<f32>(0.50, 0.70), sdr_white_nits)
    ) * (1.0 / 3.0);
    let local_amb = sample_env(screen_uv, sdr_white_nits);
    let ambient = mix(global_amb, local_amb, 0.50);

    // Extract specular punch from bright wallpaper sources while preserving ambient warmth.
    let spec_luma = luma_working(hybrid_spec);
    let highlight_boost = 0.72 + 0.95 * smoothstep(0.18, 1.05, spec_luma);
    return EnvLighting(hybrid_spec * highlight_boost, ambient);
}

fn metallic_f0(raw_srgb: vec3<f32>, is_plate: bool) -> vec3<f32> {
    var lin = srgb_to_linear(raw_srgb);
    if ((u.flags & FLAG_OUTPUT_HDR) != 0u) {
        lin = rec709_to_bt2020(lin);
    }
    if (is_plate) {
        return lin;
    }
    // Lift very dark border colors slightly so brushed gunmetal still shows specular grain.
    let l = luma_working(lin);
    let lift = clamp((0.28 - l) / 0.28, 0.0, 1.0) * 0.16;
    return mix(lin, vec3<f32>(0.52, 0.54, 0.58), lift);
}

fn soft_shoulder(rgb: vec3<f32>) -> vec3<f32> {
    let x = max(rgb, vec3<f32>(0.0));
    return x / (vec3<f32>(1.0) + x * 0.22);
}

fn shade_border_ring(
    in_local: vec2<f32>,
    screen_uv: vec2<f32>,
    d_outer: f32,
    grad_outer: vec2<f32>,
    grain: vec2<f32>,
    sdr_white_nits: f32,
) -> vec3<f32> {
    let w = u.widths;
    let max_w = max(max(w.x, w.y), max(w.z, w.w));
    let safe_w = max(max_w, 1.0);
    let depth = clamp(-d_outer / safe_w, 0.0, 1.0);

    // Machined chamfer profile: crisp outer bevel, slightly crowned satin face, subtle inner lip.
    let outer_bevel = (1.0 - smoothstep(0.0, 0.34, depth)) * 0.78;
    let inner_bevel = smoothstep(0.68, 1.0, depth) * 0.36;
    let crown = (0.48 - depth) * 0.42;
    let slope = outer_bevel + crown - inner_bevel;

    // Perturb normal along bevel + brushed cross-grain micro-grooves.
    let bevel_strength = clamp(u.metal_params.z, 0.25, 2.0);
    let nx = grad_outer.x * slope * bevel_strength + grain.y * 0.05;
    let ny = grad_outer.y * slope * bevel_strength + grain.x * 0.16 + grain.y * 0.08;
    let n = normalize(vec3<f32>(nx, ny, 1.0));

    let is_light = (u.flags & FLAG_IS_LIGHT) != 0u;
    let focused = (u.flags & FLAG_FOCUSED) != 0u;
    let intensity = clamp(u.metal_params.x, 0.0, 2.5);
    let lighting = sample_hybrid_lighting(n, screen_uv, grain, sdr_white_nits, is_light);

    let f0 = metallic_f0(u.base_color.rgb, false);
    let ndotv = clamp(n.z, 0.0, 1.0);
    let fresnel = pow(1.0 - ndotv, 4.0);
    let metal_refl = f0 + (vec3<f32>(1.0) - f0) * (fresnel * 0.72);

    // Anisotropic horizontal brushed sheen band: catches vertical/diagonal light strongly.
    let grain_mod = 1.0 + grain.x * 0.075 + grain.y * 0.04;
    let aniso_band = 0.76 + 0.44 * exp(-pow((n.y * 2.6 + grain.x * 0.35), 2.0));
    let focus_gain = select(0.76, 1.18, focused);

    // Subtle directional rim highlight along the outer/inner machined chamfers.
    let rim_mask = smoothstep(0.32, 0.0, depth) * 0.55 + smoothstep(0.74, 1.0, depth) * 0.28;
    let base_term = f0 * grain_mod * (vec3<f32>(select(0.44, 0.54, is_light)) + lighting.ambient * 0.52);
    let spec_term = metal_refl
        * lighting.specular
        * aniso_band
        * (0.72 + rim_mask * 0.65)
        * focus_gain
        * intensity;
    return base_term + spec_term;
}

fn shade_ssd_plate(
    in_local: vec2<f32>,
    screen_uv: vec2<f32>,
    grain: vec2<f32>,
    sdr_white_nits: f32,
) -> vec3<f32> {
    let safe_size = max(u.rect_size, vec2<f32>(1.0, 1.0));
    let uv_local = clamp(in_local / safe_size, vec2<f32>(0.0), vec2<f32>(1.0));

    // Gentle machined top micro-chamfer + subtle vertical satin curvature across titlebar height.
    let top_chamfer = (1.0 - smoothstep(0.0, 2.2, in_local.y)) * 0.48;
    let bot_shade = smoothstep(safe_size.y - 2.5, safe_size.y, in_local.y) * 0.14;
    let nx = (uv_local.x - 0.5) * 0.14 + grain.y * 0.03;
    let ny = -top_chamfer + (uv_local.y - 0.42) * 0.24 + bot_shade + grain.x * 0.13 + grain.y * 0.06;
    let n = normalize(vec3<f32>(nx, ny, 1.0));

    let is_light = (u.flags & FLAG_IS_LIGHT) != 0u;
    let focused = (u.flags & FLAG_FOCUSED) != 0u;
    let intensity = clamp(u.metal_params.x, 0.0, 2.5);
    let lighting = sample_hybrid_lighting(n, screen_uv, grain, sdr_white_nits, is_light);

    let header_base = metallic_f0(u.base_color.rgb, true);
    let border_tint = metallic_f0(u.accent_color.rgb, false);
    let tinted_base = mix(header_base, border_tint, select(0.10, 0.16, focused));

    let grain_mod = 1.0 + grain.x * 0.032 + grain.y * 0.018;
    let aniso_sheen = 0.68 + 0.52 * exp(-pow((n.y * 3.1 + grain.x * 0.30), 2.0));
    let focus_gain = select(0.55, 0.92, focused);

    // Keep SSD titlebar luminance disciplined so title text, icons, and buttons maintain >=4.5:1 contrast.
    let spec_weight = select(0.24, 0.28, is_light) * focus_gain * intensity;
    let ambient_tint = mix(vec3<f32>(1.0), lighting.ambient, select(0.18, 0.16, is_light));
    let base_luma = luma_working(header_base);
    let max_spec_add = select(
        max(0.11, base_luma * 0.72),
        0.24,
        is_light,
    );

    let spec_tint = mix(vec3<f32>(1.0), border_tint + vec3<f32>(0.45), 0.32);
    var spec_add = spec_tint * lighting.specular * aniso_sheen * spec_weight;
    let add_luma = luma_working(spec_add);
    if (add_luma > max_spec_add && add_luma > 1e-5) {
        spec_add = spec_add * (max_spec_add / add_luma);
    }

    // Crisp top-edge machined catchlight.
    let top_glint = top_chamfer * lighting.specular * select(0.32, 0.42, focused) * intensity;
    let top_glint_clamped = min(top_glint, vec3<f32>(select(0.28, 0.45, is_light)));

    return tinted_base * grain_mod * ambient_tint + spec_add + top_glint_clamped;
}

@fragment
fn fs_main(in: VertexOut) -> @location(0) vec4<f32> {
    // Compute derivatives in uniform control flow before branching.
    let dpos_dx = dpdx(in.local_pos);
    let dpos_dy = dpdy(in.local_pos);
    let aa_scale = u.clip_row2.w;

    let half = u.rect_size * 0.5;
    let p = in.local_pos - half;
    let d_outer = sd_rounded(p, half, u.radii);
    let grad_outer = sd_rounded_grad(p, half, u.radii);
    let d_outer_screen = to_screen_dist(d_outer, grad_outer, dpos_dx, dpos_dy, aa_scale);
    let cov_outer = 1.0 - smoothstep(-0.5, 0.5, d_outer_screen);

    let is_plate = (u.flags & FLAG_PLATE_MODE) != 0u;
    var coverage = cov_outer;
    if (!is_plate) {
        let w = u.widths;
        let ih = max(half - vec2<f32>(w.y + w.w, w.x + w.z) * 0.5, vec2<f32>(0.0));
        let ic = half + vec2<f32>(w.w - w.y, w.x - w.z) * 0.5;
        let cut = vec4<f32>(max(w.x, w.w), max(w.x, w.y), max(w.z, w.y), max(w.z, w.w));
        let iradii = sign(u.radii) * max(abs(u.radii) - cut, vec4<f32>(0.0));
        let p_inner = in.local_pos - ic;
        let d_inner = sd_rounded(p_inner, ih, iradii);
        let grad_inner = sd_rounded_grad(p_inner, ih, iradii);
        let d_inner_screen = to_screen_dist(d_inner, grad_inner, dpos_dx, dpos_dy, aa_scale);
        let cov_inner = 1.0 - smoothstep(-0.5, 0.5, d_inner_screen);
        coverage = clamp(cov_outer - cov_inner, 0.0, 1.0);
    }

    if ((u.flags & FLAG_CLIP_RECT) != 0u) {
        let clip_size = max(u.clip_rect.zw, vec2<f32>(0.0, 0.0));
        let clip_half = 0.5 * clip_size;
        let clip_center = u.clip_rect.xy + clip_half;
        let clip_r = clamp(u.clip_corner_radius, 0.0, 0.5 * min(clip_size.x, clip_size.y));
        let p_clip = in.local_pos - clip_center;
        let clip_radii = vec4<f32>(clip_r);
        let d_clip = sd_rounded(p_clip, clip_half, clip_radii);
        let grad_clip = sd_rounded_grad(p_clip, clip_half, clip_radii);
        let d_clip_screen = to_screen_dist(d_clip, grad_clip, dpos_dx, dpos_dy, aa_scale);
        let clip_cov = 1.0 - smoothstep(-0.5, 0.5, d_clip_screen);
        coverage = min(coverage, clip_cov);
    }

    let alpha = clamp(u.opacity, 0.0, 1.0) * coverage;
    if (alpha <= 1e-4) {
        discard;
    }

    let screen_uv = screen_space_uv(in.clip_pos.xy, u.screen_meta.xy, u.transform_code);
    let grain = brushed_grain(in.local_pos);
    let sdr_white_nits = max(u.screen_meta.z, 80.0);

    var lit_rgb: vec3<f32>;
    if (is_plate) {
        lit_rgb = shade_ssd_plate(in.local_pos, screen_uv, grain, sdr_white_nits);
    } else {
        lit_rgb = shade_border_ring(in.local_pos, screen_uv, d_outer, grad_outer, grain, sdr_white_nits);
    }

    var out_rgb: vec3<f32>;
    if ((u.flags & FLAG_OUTPUT_HDR) != 0u) {
        let hdr_peak = max(u.screen_meta.w, sdr_white_nits);
        let max_nits = select(
            min(hdr_peak, sdr_white_nits * 2.2),
            min(hdr_peak, sdr_white_nits * 1.18),
            is_plate,
        );
        out_rgb = clamp(lit_rgb * sdr_white_nits, vec3<f32>(0.0), vec3<f32>(max_nits));
    } else {
        let mapped = clamp(soft_shoulder(lit_rgb), vec3<f32>(0.0), vec3<f32>(1.0));
        out_rgb = select(linear_to_srgb(mapped), mapped, (u.flags & FLAG_TARGET_SRGB) != 0u);
    }

    return vec4<f32>(out_rgb * alpha, alpha);
}
