// Scissor-clipped separable Gaussian frosted-glass backdrop blur, rounded-SDF glass composite,
// and analytical rounded-rect drop shadow shaders for `kylver-gpu`.

struct BlurUniforms {
    // `[rect.x, rect.y, rect.width, rect.height]` in output pixels.
    rect: vec4<f32>,
    // `[output_width, output_height, corner_radius_px, opacity]` (`opacity` in `0.0..=1.0`).
    output_and_style: vec4<f32>,
    // `[dir_x, dir_y, blur_radius_px, blur_sigma]` for separable Gaussian blur passes.
    blur_params: vec4<f32>,
    // `[uv_min_x, uv_min_y, uv_max_x, uv_max_y]` clamped texture sampling bounds.
    uv_bounds: vec4<f32>,
    // Straight RGBA frosted-glass tint `[r, g, b, a]` (linearized on sRGB targets).
    tint_rgba: vec4<f32>,
    // `[shadow_offset_x, shadow_offset_y, shadow_radius_px, shadow_opacity]`.
    shadow_params: vec4<f32>,
    // Straight RGBA drop-shadow color `[r, g, b, a]` (linearized on sRGB targets).
    shadow_color: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u: BlurUniforms;

@group(1) @binding(0)
var src_tex: texture_2d<f32>;

@group(1) @binding(1)
var src_sampler: sampler;

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    let pos = positions[vid];
    return vec4<f32>(pos, 0.0, 1.0);
}

// Exact Euclidean signed distance to an axis-aligned rounded rectangle centered at the origin.
// Negative inside, zero on the boundary, positive outside.
fn rounded_rect_sdf(p: vec2<f32>, half_size: vec2<f32>, radius: f32) -> f32 {
    let r = clamp(radius, 0.0, min(half_size.x, half_size.y));
    let q = abs(p) - (half_size - vec2<f32>(r, r));
    return length(max(q, vec2<f32>(0.0, 0.0))) + min(max(q.x, q.y), 0.0) - r;
}

// Abramowitz & Stegun 7.1.26 approximation to `erf(x)` (max absolute error < 1.5e-7, NaN-free).
fn approx_erf(x: f32) -> f32 {
    let s = sign(x);
    let ax = abs(x);
    let t = 1.0 / (1.0 + 0.3275911 * ax);
    let poly = ((((1.061405429 * t - 1.453152027) * t + 1.421413741) * t - 0.284496736) * t + 0.254829592) * t;
    return s * (1.0 - poly * exp(-ax * ax));
}

// Separable 1D Gaussian blur using hardware linear-filter tap pairing.
// Scissor-clipped on the host to each region's padded bounding box.
@fragment
fn fs_blur(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let inv_size = vec2<f32>(1.0, 1.0) / max(u.output_and_style.xy, vec2<f32>(1.0, 1.0));
    let base_uv = pos.xy * inv_size;
    let uv_min = u.uv_bounds.xy;
    let uv_max = u.uv_bounds.zw;
    let step_uv = u.blur_params.xy * inv_size;
    let radius = i32(clamp(u.blur_params.z, 1.0, 64.0));
    let sigma = max(u.blur_params.w, 0.5);
    let inv_two_sigma_sq = 0.5 / (sigma * sigma);

    var acc = textureSampleLevel(src_tex, src_sampler, clamp(base_uv, uv_min, uv_max), 0.0);
    var weight_sum = 1.0;

    for (var i: i32 = 1; i <= radius; i = i + 2) {
        let fi = f32(i);
        let w1 = exp(-(fi * fi) * inv_two_sigma_sq);
        if (i + 1 <= radius) {
            let fi2 = f32(i + 1);
            let w2 = exp(-(fi2 * fi2) * inv_two_sigma_sq);
            let w_pair = w1 + w2;
            let offset = (fi * w1 + fi2 * w2) / max(w_pair, 1e-6);
            let uv_pos = clamp(base_uv + step_uv * offset, uv_min, uv_max);
            let uv_neg = clamp(base_uv - step_uv * offset, uv_min, uv_max);
            let s_pos = textureSampleLevel(src_tex, src_sampler, uv_pos, 0.0);
            let s_neg = textureSampleLevel(src_tex, src_sampler, uv_neg, 0.0);
            acc = acc + (s_pos + s_neg) * w_pair;
            weight_sum = weight_sum + 2.0 * w_pair;
        } else {
            let uv_pos = clamp(base_uv + step_uv * fi, uv_min, uv_max);
            let uv_neg = clamp(base_uv - step_uv * fi, uv_min, uv_max);
            let s_pos = textureSampleLevel(src_tex, src_sampler, uv_pos, 0.0);
            let s_neg = textureSampleLevel(src_tex, src_sampler, uv_neg, 0.0);
            acc = acc + (s_pos + s_neg) * w1;
            weight_sum = weight_sum + 2.0 * w1;
        }
    }

    return acc / max(weight_sum, 1e-6);
}

// Rounded-SDF frosted-glass backdrop composite (premultiplied alpha output).
// Samples `src_tex` (`scratch_b`), clips to the exact rounded-rect SDF with 1px analytical AA,
// applies `tint_rgba`, and outputs premultiplied alpha onto `target_view`.
@fragment
fn fs_composite(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let rect_origin = u.rect.xy;
    let rect_size = u.rect.zw;
    let half_size = rect_size * 0.5;
    let center = rect_origin + half_size;
    let dist = rounded_rect_sdf(pos.xy - center, half_size, u.output_and_style.z);
    let coverage = 1.0 - smoothstep(-0.5, 0.5, dist);
    if (coverage <= 0.0) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }

    let inv_size = vec2<f32>(1.0, 1.0) / max(u.output_and_style.xy, vec2<f32>(1.0, 1.0));
    let uv = clamp(pos.xy * inv_size, u.uv_bounds.xy, u.uv_bounds.zw);
    let blurred = textureSampleLevel(src_tex, src_sampler, uv, 0.0);
    let opacity = clamp(u.output_and_style.w, 0.0, 1.0);
    let tint_a = clamp(u.tint_rgba.a, 0.0, 1.0) * opacity;
    let rgb = mix(blurred.rgb, u.tint_rgba.rgb, tint_a);
    return vec4<f32>(rgb * coverage, coverage);
}

// Analytical rounded-rect soft drop shadow masked cleanly outside the panel's rounded rect
// (premultiplied alpha output).
@fragment
fn fs_shadow(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let rect_origin = u.rect.xy;
    let rect_size = u.rect.zw;
    let half_size = rect_size * 0.5;
    let panel_center = rect_origin + half_size;
    let corner_radius = u.output_and_style.z;

    let panel_dist = rounded_rect_sdf(pos.xy - panel_center, half_size, corner_radius);
    let outside_panel = smoothstep(-0.5, 0.5, panel_dist);
    if (outside_panel <= 0.0) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }

    let shadow_center = panel_center + u.shadow_params.xy;
    let shadow_dist = rounded_rect_sdf(pos.xy - shadow_center, half_size, corner_radius);
    let sigma = max(u.shadow_params.z * 0.5, 0.5);
    let falloff = 0.5 * (1.0 - approx_erf(shadow_dist / (1.41421356 * sigma)));

    let alpha = clamp(u.shadow_color.a, 0.0, 1.0)
        * falloff
        * outside_panel
        * clamp(u.shadow_params.w, 0.0, 1.0);
    if (alpha <= 0.0) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    return vec4<f32>(u.shadow_color.rgb * alpha, alpha);
}
