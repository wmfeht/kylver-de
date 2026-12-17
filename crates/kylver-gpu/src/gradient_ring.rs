// SPDX-License-Identifier: MIT

//! Safe `wgpu` SDF rounded-rect gradient-ring pipeline executed inline inside Rune's render pass
//! via `Renderer::draw_with` (`KIND_EFFECT`) for angled linear, conic, and multi-stop (>2) border
//! rings.

use bytemuck::{Pod, Zeroable};
use kylver_core::MAX_DECORATION_GRADIENT_STOPS;
use rune::render::OFFSCREEN_FORMAT;

use crate::error::GpuError;

/// Maximum gradient-ring effect draws encoded in a single decoration pass.
const MAX_EFFECTS_PER_PASS: usize = 8;

/// GPU parameters for a single angled linear, conic, or multi-stop rounded-rect border ring.
#[derive(Debug, Clone, PartialEq)]
pub struct GradientRingDraw {
    /// Outer border rectangle `[x, y, width, height]` in target surface pixels.
    pub rect: [f32; 4],
    /// Signed per-corner radii `[tl, tr, br, bl]` in pixels (negative = continuous corners).
    pub radii: [f32; 4],
    /// Per-side border stroke widths `[top, right, bottom, left]` in pixels.
    pub widths: [f32; 4],
    /// `true` for conic sweep around the window center; `false` for directional linear gradient.
    pub is_conic: bool,
    /// Gradient angle in radians.
    pub angle_rad: f32,
    /// Number of active color stops (`2..=8`).
    pub stop_count: u32,
    /// Ordered stop positions (`0.0..=1.0`) and premultiplied sRGB RGBA colors.
    pub stops: [(f32, [f32; 4]); MAX_DECORATION_GRADIENT_STOPS],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GradientRingUniform {
    /// `[viewport_w, viewport_h, is_conic, angle_rad]`
    viewport: [f32; 4],
    /// `[x, y, width, height]`
    rect: [f32; 4],
    /// Signed per-corner radii `[tl, tr, br, bl]`
    radii: [f32; 4],
    /// Per-side widths `[top, right, bottom, left]`
    widths: [f32; 4],
    /// `[stop_count, 0, 0, 0]`
    stop_meta: [f32; 4],
    /// Up to 8 stop positions packed as two `vec4<f32>`.
    stop_pos: [[f32; 4]; 2],
    /// Up to 8 premultiplied sRGB RGBA colors.
    stop_colors: [[f32; 4]; MAX_DECORATION_GRADIENT_STOPS],
}

const GRADIENT_RING_WGSL: &str = r#"
struct Uniforms {
    viewport: vec4<f32>,
    rect: vec4<f32>,
    radii: vec4<f32>,
    widths: vec4<f32>,
    stop_meta: vec4<f32>,
    stop_pos: array<vec4<f32>, 2>,
    stop_colors: array<vec4<f32>, 8>,
};

@group(0) @binding(0) var<uniform> u: Uniforms;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) screen: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vi: u32) -> VsOut {
    let corners = array<vec2<f32>, 4>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 1.0),
    );
    let c = corners[vi];
    let pad = 1.5;
    let p = u.rect.xy - vec2<f32>(pad) + c * (u.rect.zw + vec2<f32>(pad * 2.0));
    let vp = max(u.viewport.xy, vec2<f32>(1.0));
    let ndc = vec2<f32>((p.x / vp.x) * 2.0 - 1.0, 1.0 - (p.y / vp.y) * 2.0);
    var out: VsOut;
    out.pos = vec4<f32>(ndc, 0.0, 1.0);
    out.screen = p;
    return out;
}

fn sd_rounded(p: vec2<f32>, half: vec2<f32>, radii: vec4<f32>) -> f32 {
    let r_top = select(radii.x, radii.y, p.x > 0.0);
    let r_bot = select(radii.w, radii.z, p.x > 0.0);
    let r_signed = select(r_top, r_bot, p.y > 0.0);
    let r = min(abs(r_signed), min(half.x, half.y));
    let q = abs(p) - half + vec2<f32>(r);
    if (r_signed < 0.0 && r > 0.0) {
        // Smooth superellipse (n ~= 3.2) approximation for continuous squircle corners.
        let m = max(q, vec2<f32>(0.0)) / max(r, 1e-4);
        let lp = pow(pow(m.x, 3.2) + pow(m.y, 3.2), 1.0 / 3.2) * r;
        return min(max(q.x, q.y), 0.0) + lp - r;
    }
    return min(max(q.x, q.y), 0.0) + length(max(q, vec2<f32>(0.0))) - r;
}

fn stop_p(idx: u32) -> f32 {
    let vec_i = idx / 4u;
    let lane = idx % 4u;
    let v = u.stop_pos[vec_i];
    if (lane == 0u) { return v.x; }
    if (lane == 1u) { return v.y; }
    if (lane == 2u) { return v.z; }
    return v.w;
}

fn sample_stops(t: f32) -> vec4<f32> {
    let count = clamp(u32(u.stop_meta.x + 0.5), 2u, 8u);
    if (t <= stop_p(0u)) {
        return u.stop_colors[0];
    }
    for (var i: u32 = 1u; i < 8u; i = i + 1u) {
        if (i >= count) {
            break;
        }
        let p1 = stop_p(i);
        if (t <= p1) {
            let p0 = stop_p(i - 1u);
            let span = max(p1 - p0, 1e-5);
            let f = clamp((t - p0) / span, 0.0, 1.0);
            return mix(u.stop_colors[i - 1u], u.stop_colors[i], f);
        }
    }
    return u.stop_colors[count - 1u];
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let half = u.rect.zw * 0.5;
    let center = u.rect.xy + half;
    let p = in.screen - center;

    let d_outer = sd_rounded(p, half, u.radii);

    let w = u.widths;
    let ih = max(half - vec2<f32>(w.y + w.w, w.x + w.z) * 0.5, vec2<f32>(0.0));
    let ic = center + vec2<f32>(w.w - w.y, w.x - w.z) * 0.5;
    let cut = vec4<f32>(max(w.x, w.w), max(w.x, w.y), max(w.z, w.y), max(w.z, w.w));
    let iradii = sign(u.radii) * max(abs(u.radii) - cut, vec4<f32>(0.0));
    let d_inner = sd_rounded(in.screen - ic, ih, iradii);

    let cov_outer = clamp(0.5 - d_outer, 0.0, 1.0);
    let cov_inner = clamp(0.5 - d_inner, 0.0, 1.0);
    let ring = clamp(cov_outer - cov_inner, 0.0, 1.0);
    if (ring <= 1e-4) {
        discard;
    }

    let angle = u.viewport.w;
    var t: f32;
    if (u.viewport.z > 0.5) {
        let a = atan2(p.y, p.x) - angle;
        let turn = a * 0.159154943;
        t = turn - floor(turn);
    } else {
        let dir = vec2<f32>(cos(angle), sin(angle));
        let proj_half = max(abs(dir.x) * half.x + abs(dir.y) * half.y, 1.0);
        t = clamp(0.5 + dot(p, dir) / (proj_half * 2.0), 0.0, 1.0);
    }

    let col = sample_stops(t);
    return col * ring;
}
"#;

/// Compiled `wgpu` pipeline and fixed slot uniform buffers for inline gradient-ring border draws.
pub struct GradientRingPipeline {
    pipeline: wgpu::RenderPipeline,
    uniform_buffers: Vec<wgpu::Buffer>,
    bind_groups: Vec<wgpu::BindGroup>,
}

impl std::fmt::Debug for GradientRingPipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GradientRingPipeline")
            .field("slots", &self.bind_groups.len())
            .finish_non_exhaustive()
    }
}

impl GradientRingPipeline {
    /// Compiles the gradient-ring WGSL pipeline and allocates uniform slots on `device`.
    ///
    /// # Errors
    /// Returns [`GpuError::RendererInit`] if shader compilation or pipeline creation fails.
    pub fn new(device: &wgpu::Device) -> Result<Self, GpuError> {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kylver-gradient-ring-wgsl"),
            source: wgpu::ShaderSource::Wgsl(GRADIENT_RING_WGSL.into()),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kylver-gradient-ring-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("kylver-gradient-ring-layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kylver-gradient-ring-pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: OFFSCREEN_FORMAT,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..wgpu::PrimitiveState::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let (uniform_buffers, bind_groups) = Self::create_slots(device, &bind_group_layout);
        Ok(Self {
            pipeline,
            uniform_buffers,
            bind_groups,
        })
    }

    fn create_slots(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
    ) -> (Vec<wgpu::Buffer>, Vec<wgpu::BindGroup>) {
        let mut uniform_buffers = Vec::with_capacity(MAX_EFFECTS_PER_PASS);
        let mut bind_groups = Vec::with_capacity(MAX_EFFECTS_PER_PASS);
        let buf_size = std::mem::size_of::<GradientRingUniform>() as u64;

        for _ in 0..MAX_EFFECTS_PER_PASS {
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("kylver-gradient-ring-uniform"),
                size: buf_size,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("kylver-gradient-ring-bg"),
                layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buffer.as_entire_binding(),
                }],
            });
            uniform_buffers.push(buffer);
            bind_groups.push(bg);
        }

        (uniform_buffers, bind_groups)
    }

    /// Uploads uniform blocks for all `effects` in the current pass before opening the render pass.
    pub fn upload(&self, queue: &wgpu::Queue, viewport: (u32, u32), effects: &[GradientRingDraw]) {
        let count = effects.len().min(self.uniform_buffers.len());
        for (slot, eff) in effects.iter().take(count).enumerate() {
            let mut stop_pos = [[0.0_f32; 4]; 2];
            let mut stop_colors = [[0.0_f32; 4]; MAX_DECORATION_GRADIENT_STOPS];
            let stop_count = eff
                .stop_count
                .clamp(2, MAX_DECORATION_GRADIENT_STOPS as u32);
            for i in 0..(stop_count as usize) {
                stop_pos[i / 4][i % 4] = eff.stops[i].0;
                stop_colors[i] = eff.stops[i].1;
            }
            let uniform = GradientRingUniform {
                viewport: [
                    viewport.0 as f32,
                    viewport.1 as f32,
                    if eff.is_conic { 1.0 } else { 0.0 },
                    eff.angle_rad,
                ],
                rect: eff.rect,
                radii: eff.radii,
                widths: eff.widths,
                stop_meta: [stop_count as f32, 0.0, 0.0, 0.0],
                stop_pos,
                stop_colors,
            };
            queue.write_buffer(&self.uniform_buffers[slot], 0, bytemuck::bytes_of(&uniform));
        }
    }

    /// Records the draw call for `slot` into an open Rune `RenderPass` (`EffectHook`).
    pub fn draw_slot(&self, pass: &mut wgpu::RenderPass<'_>, slot: usize) {
        if let Some(bg) = self.bind_groups.get(slot) {
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, bg, &[]);
            pass.draw(0..4, 0..1);
        }
    }
}
