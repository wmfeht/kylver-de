// SPDX-License-Identifier: MIT

use bytemuck::{Pod, Zeroable};
use kylver_core::desktop_widgets::color::Rgba;
use kylver_core::desktop_widgets::mesh::{MeshGrid, MeshPoint};
use kylver_protocol::desktop_widgets::{DesktopMeshRecord, WireRect};

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct MeshCellUniform {
    pub viewport: [f32; 4],
    pub bounds: [f32; 4],
    pub clip_rect: [f32; 4],
    pub clip_meta: [f32; 4],
    pub p00_p10: [f32; 4],
    pub p01_p11: [f32; 4],
    pub c00: [f32; 4],
    pub c10: [f32; 4],
    pub c01: [f32; 4],
    pub c11: [f32; 4],
}

pub const DESKTOP_MESH_WGSL: &str = r#"
struct MeshCellUniform {
    viewport: vec4<f32>,
    bounds: vec4<f32>,
    clip_rect: vec4<f32>,
    clip_meta: vec4<f32>,
    p00_p10: vec4<f32>,
    p01_p11: vec4<f32>,
    c00: vec4<f32>,
    c10: vec4<f32>,
    c01: vec4<f32>,
    c11: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: MeshCellUniform;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) local_xy: vec2<f32>,
    @location(1) screen_xy: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> VsOut {
    let p00 = u.p00_p10.xy;
    let p10 = u.p00_p10.zw;
    let p01 = u.p01_p11.xy;
    let p11 = u.p01_p11.zw;
    let quad = array<vec2<f32>, 6>(p00, p10, p11, p00, p11, p01);
    let local = quad[vi];
    let screen = u.bounds.xy + local * u.bounds.zw;
    let vp = max(u.viewport.xy, vec2<f32>(1.0));
    let ndc = vec2<f32>((screen.x / vp.x) * 2.0 - 1.0, 1.0 - (screen.y / vp.y) * 2.0);
    var out: VsOut;
    out.pos = vec4<f32>(ndc, 0.0, 1.0);
    out.local_xy = local;
    out.screen_xy = screen;
    return out;
}

fn cross2(a: vec2<f32>, b: vec2<f32>) -> f32 {
    return a.x * b.y - a.y * b.x;
}

fn recover_u(e: vec2<f32>, f: vec2<f32>, g: vec2<f32>, h: vec2<f32>, v: f32) -> vec3<f32> {
    if (v < -1e-4 || v > 1.0001) {
        return vec3<f32>(0.0, 0.0, 0.0);
    }
    let d = e + g * v;
    var u_val: f32;
    if (abs(d.x) >= abs(d.y)) {
        if (abs(d.x) <= 1e-6) {
            return vec3<f32>(0.0, 0.0, 0.0);
        }
        u_val = (h.x - f.x * v) / d.x;
    } else {
        if (abs(d.y) <= 1e-6) {
            return vec3<f32>(0.0, 0.0, 0.0);
        }
        u_val = (h.y - f.y * v) / d.y;
    }
    if (u_val < -1e-4 || u_val > 1.0001) {
        return vec3<f32>(0.0, 0.0, 0.0);
    }
    return vec3<f32>(clamp(u_val, 0.0, 1.0), clamp(v, 0.0, 1.0), 1.0);
}

fn solve_uv(target: vec2<f32>) -> vec3<f32> {
    let p00 = u.p00_p10.xy;
    let p10 = u.p00_p10.zw;
    let p01 = u.p01_p11.xy;
    let p11 = u.p01_p11.zw;
    let e = p10 - p00;
    let f = p01 - p00;
    let g = p00 - p10 + p11 - p01;
    let h = target - p00;

    if (abs(g.x) + abs(g.y) <= 1e-6) {
        let det = cross2(e, f);
        if (abs(det) <= 1e-6) {
            return vec3<f32>(0.0);
        }
        let u_val = cross2(h, f) / det;
        let v_val = cross2(e, h) / det;
        if (u_val < -1e-4 || u_val > 1.0001 || v_val < -1e-4 || v_val > 1.0001) {
            return vec3<f32>(0.0);
        }
        return vec3<f32>(clamp(u_val, 0.0, 1.0), clamp(v_val, 0.0, 1.0), 1.0);
    }

    let k2 = cross2(g, f);
    let k1 = cross2(e, f) + cross2(h, g);
    let k0 = cross2(h, e);
    if (abs(k2) <= 1e-6) {
        if (abs(k1) <= 1e-6) {
            return vec3<f32>(0.0);
        }
        return recover_u(e, f, g, h, -k0 / k1);
    }
    let disc = k1 * k1 - 4.0 * k2 * k0;
    if (disc < -1e-6) {
        return vec3<f32>(0.0);
    }
    let root = sqrt(max(disc, 0.0));
    let sign_k1 = select(-1.0, 1.0, k1 >= 0.0);
    // Citardauq form avoids catastrophic cancellation when k1^2 >> 4*k2*k0.
    let q = -0.5 * (k1 + sign_k1 * root);
    let res1 = recover_u(e, f, g, h, q / k2);
    if (res1.z > 0.5) {
        return res1;
    }
    if (abs(q) > 1e-6) {
        return recover_u(e, f, g, h, k0 / q);
    }
    return vec3<f32>(0.0);
}

fn smoothstep_unit(t: f32) -> f32 {
    let x = clamp(t, 0.0, 1.0);
    return x * x * (3.0 - 2.0 * x);
}

fn linear_to_srgb_ch(c: f32) -> f32 {
    let v = clamp(c, 0.0, 1.0);
    if (v <= 0.0031308) {
        return v * 12.92;
    }
    return 1.055 * pow(v, 1.0 / 2.4) - 0.055;
}

fn dither_noise(px: vec2<f32>) -> f32 {
    let px_x = u32(max(px.x, 0.0));
    let px_y = u32(max(px.y, 0.0));
    var h = (px_x * 0x9E3779B9u) ^ (px_y * 0x85EBCA6Bu);
    h = h ^ (h >> 16u);
    h = h * 0x7FEB352Du;
    h = h ^ (h >> 15u);
    let unit = f32(h & 0xFFFFu) / 65535.0;
    return (unit - 0.5) / 255.0;
}

fn clip_coverage(screen_xy: vec2<f32>) -> f32 {
    let half_size = u.clip_rect.zw * 0.5;
    if (half_size.x <= 0.0 || half_size.y <= 0.0) {
        return 0.0;
    }
    let p = abs(screen_xy - (u.clip_rect.xy + half_size));
    let r = min(max(u.clip_meta.x, 0.0), min(half_size.x, half_size.y));
    let q = p - half_size + vec2<f32>(r);
    let dist = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
    return clamp(0.5 - dist, 0.0, 1.0);
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let cov = clip_coverage(in.screen_xy);
    if (cov <= 1e-4) {
        discard;
    }
    let uv = solve_uv(in.local_xy);
    if (uv.z < 0.5) {
        discard;
    }
    let su = smoothstep_unit(uv.x);
    let sv = smoothstep_unit(uv.y);
    let top = mix(u.c00, u.c10, su);
    let bot = mix(u.c01, u.c11, su);
    let premul = mix(top, bot, sv) * (cov * clamp(u.clip_meta.y, 0.0, 1.0));
    if (premul.a <= 0.0) {
        return vec4<f32>(0.0);
    }
    let dither = select(0.0, dither_noise(in.screen_xy - u.bounds.xy), u.clip_meta.z > 0.5);
    let inv_a = 1.0 / premul.a;
    let sr = clamp(linear_to_srgb_ch(premul.r * inv_a) + dither, 0.0, 1.0);
    let sg = clamp(linear_to_srgb_ch(premul.g * inv_a) + dither, 0.0, 1.0);
    let sb = clamp(linear_to_srgb_ch(premul.b * inv_a) + dither, 0.0, 1.0);
    return vec4<f32>(sr * premul.a, sg * premul.a, sb * premul.a, premul.a);
}
"#;

pub fn build_validated_mesh_grid(record: &DesktopMeshRecord) -> Result<MeshGrid, String> {
    let points = record
        .points
        .iter()
        .map(|p| MeshPoint::new(p.x, p.y, Rgba::from_array([p.r, p.g, p.b, p.a])))
        .collect();
    MeshGrid::new(usize::from(record.rows), usize::from(record.cols), points)
        .map_err(|err| format!("{err:?}"))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeshDrawSpec {
    pub viewport: (u32, u32),
    pub bounds: WireRect,
    pub clip_rect: WireRect,
    pub clip_radius: f32,
    pub opacity: f32,
    pub dither: bool,
}

pub fn build_cell_uniforms(spec: MeshDrawSpec, grid: &MeshGrid) -> Vec<MeshCellUniform> {
    let cell_count = (grid.rows() - 1) * (grid.cols() - 1);
    let mut out = Vec::with_capacity(cell_count);
    let vp = [spec.viewport.0 as f32, spec.viewport.1 as f32, 0.0, 0.0];
    let bounds_vec = [
        spec.bounds.x,
        spec.bounds.y,
        spec.bounds.width,
        spec.bounds.height,
    ];
    let clip_vec = [
        spec.clip_rect.x,
        spec.clip_rect.y,
        spec.clip_rect.width,
        spec.clip_rect.height,
    ];
    let clip_meta = [
        spec.clip_radius,
        spec.opacity,
        if spec.dither { 1.0 } else { 0.0 },
        0.0,
    ];

    for row in 0..(grid.rows() - 1) {
        for col in 0..(grid.cols() - 1) {
            let cell = grid.cell(row, col);
            let c00 = cell.p00.color.to_premul_linear();
            let c10 = cell.p10.color.to_premul_linear();
            let c01 = cell.p01.color.to_premul_linear();
            let c11 = cell.p11.color.to_premul_linear();
            out.push(MeshCellUniform {
                viewport: vp,
                bounds: bounds_vec,
                clip_rect: clip_vec,
                clip_meta,
                p00_p10: [cell.p00.x, cell.p00.y, cell.p10.x, cell.p10.y],
                p01_p11: [cell.p01.x, cell.p01.y, cell.p11.x, cell.p11.y],
                c00: [c00.r, c00.g, c00.b, c00.a],
                c10: [c10.r, c10.g, c10.b, c10.a],
                c01: [c01.r, c01.g, c01.b, c01.a],
                c11: [c11.r, c11.g, c11.b, c11.a],
            });
        }
    }
    out
}
