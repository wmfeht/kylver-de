// SPDX-License-Identifier: MIT

use crate::wgpu;
use bytemuck::{Pod, Zeroable};
use kylver_core::MAX_DECORATION_GRADIENT_STOPS;
use rune::render::OFFSCREEN_FORMAT;

use crate::device::VulkanHostContext;
use crate::error::GpuError;

const INITIAL_GRADIENT_SLOTS: usize = 16;

#[derive(Debug, Clone, PartialEq)]
pub struct GradientRingDraw {
    pub rect: [f32; 4],
    pub radii: [f32; 4],
    pub widths: [f32; 4],
    pub is_conic: bool,
    pub angle_rad: f32,
    pub stop_count: u32,
    pub stops: [(f32, [f32; 4]); MAX_DECORATION_GRADIENT_STOPS],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GradientRingUniform {
    viewport: [f32; 4],
    rect: [f32; 4],
    radii: [f32; 4],
    widths: [f32; 4],
    stop_meta: [f32; 4],
    stop_pos: [[f32; 4]; 2],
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

pub struct GradientRingPipeline {
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    uniform_buffer: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    stride: u64,
    capacity: usize,
    slot_cursor: usize,
}

impl std::fmt::Debug for GradientRingPipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GradientRingPipeline")
            .field("capacity", &self.capacity)
            .field("slot_cursor", &self.slot_cursor)
            .finish_non_exhaustive()
    }
}

impl GradientRingPipeline {
    pub fn new(device: &wgpu::Device) -> Result<Self, GpuError> {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kylver-gradient-ring-wgsl"),
            source: wgpu::ShaderSource::Wgsl(GRADIENT_RING_WGSL.into()),
        });

        let uniform_size = std::mem::size_of::<GradientRingUniform>() as u64;
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kylver-gradient-ring-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: std::num::NonZeroU64::new(uniform_size),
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

        let align = u64::from(device.limits().min_uniform_buffer_offset_alignment.max(256));
        let stride = uniform_size.div_ceil(align).saturating_mul(align);
        let (uniform_buffer, bind_group) =
            Self::create_slab(device, &bind_group_layout, stride, INITIAL_GRADIENT_SLOTS);
        Ok(Self {
            pipeline,
            bind_group_layout,
            uniform_buffer,
            bind_group,
            stride,
            capacity: INITIAL_GRADIENT_SLOTS,
            slot_cursor: 0,
        })
    }

    pub fn begin_frame(&mut self) {
        self.slot_cursor = 0;
    }

    fn create_slab(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        stride: u64,
        capacity: usize,
    ) -> (wgpu::Buffer, wgpu::BindGroup) {
        let uniform_size = std::mem::size_of::<GradientRingUniform>() as u64;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kylver-gradient-ring-uniform-slab"),
            size: stride.saturating_mul(capacity as u64),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kylver-gradient-ring-bg"),
            layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &buffer,
                    offset: 0,
                    size: std::num::NonZeroU64::new(uniform_size),
                }),
            }],
        });
        (buffer, bg)
    }

    fn ensure_capacity(&mut self, device: &wgpu::Device, needed: usize) -> bool {
        if needed <= self.capacity {
            return false;
        }
        let next_cap = needed.next_power_of_two().max(INITIAL_GRADIENT_SLOTS);
        let (buffer, bg) =
            Self::create_slab(device, &self.bind_group_layout, self.stride, next_cap);
        self.uniform_buffer = buffer;
        self.bind_group = bg;
        self.capacity = next_cap;
        true
    }

    pub fn upload(
        &mut self,
        ctx: &VulkanHostContext,
        viewport: (u32, u32),
        effects: &[GradientRingDraw],
    ) -> usize {
        if effects.is_empty() {
            return self.slot_cursor;
        }
        let needed = self.slot_cursor.saturating_add(effects.len());
        let base_slot = if self.ensure_capacity(ctx.device(), needed) {
            0
        } else {
            self.slot_cursor
        };
        let queue = ctx.queue();
        for (i, eff) in effects.iter().enumerate() {
            let uniform = build_gradient_uniform(viewport, eff);
            let byte_offset = ((base_slot + i) as u64).saturating_mul(self.stride);
            queue.write_buffer(
                &self.uniform_buffer,
                byte_offset,
                bytemuck::bytes_of(&uniform),
            );
        }
        self.slot_cursor = base_slot.saturating_add(effects.len());
        base_slot
    }

    pub fn draw_slot(&self, pass: &mut wgpu::RenderPass<'_>, slot: usize) {
        if slot >= self.capacity {
            return;
        }
        let Ok(offset) = u32::try_from((slot as u64).saturating_mul(self.stride)) else {
            return;
        };
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[offset]);
        pass.draw(0..4, 0..1);
    }
}

fn build_gradient_uniform(viewport: (u32, u32), eff: &GradientRingDraw) -> GradientRingUniform {
    let mut stop_pos = [[0.0_f32; 4]; 2];
    let mut stop_colors = [[0.0_f32; 4]; MAX_DECORATION_GRADIENT_STOPS];
    let stop_count = eff
        .stop_count
        .clamp(2, MAX_DECORATION_GRADIENT_STOPS as u32);
    for s in 0..(stop_count as usize) {
        stop_pos[s / 4][s % 4] = eff.stops[s].0;
        stop_colors[s] = eff.stops[s].1;
    }
    GradientRingUniform {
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
    }
}
