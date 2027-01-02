// SPDX-License-Identifier: MIT

use std::num::NonZeroU64;

use bytemuck::{Pod, Zeroable};
use kylver_core::desktop_widgets::color::{Opacity, PremulRgba, composite_isolated_group};
use kylver_protocol::desktop_widgets::WireRect;
use rune::render::OFFSCREEN_FORMAT;

use crate::error::GpuError;
use crate::wgpu;

pub const MAX_ISOLATED_TARGET_BYTES_PER_OUTPUT: usize = 16 * 1024 * 1024;
const BYTES_PER_PIXEL: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GroupScissorRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

fn rect_has_finite_positive_area(bounds: WireRect) -> bool {
    let finite = [bounds.x, bounds.y, bounds.width, bounds.height]
        .into_iter()
        .all(f32::is_finite);
    finite && bounds.width > 0.0 && bounds.height > 0.0
}

fn clamp_scissor_axis(start: f32, extent: f32, limit: u32) -> Option<(u32, u32)> {
    let max_f = limit as f32;
    let lo = start.floor().clamp(0.0, max_f) as u32;
    let hi = (start + extent).ceil().clamp(0.0, max_f) as u32;
    (hi > lo).then_some((lo, hi - lo))
}

fn viewport_is_valid(viewport: (u32, u32)) -> bool {
    viewport.0 > 0 && viewport.1 > 0
}

#[must_use]
pub fn compute_group_scissor(bounds: WireRect, viewport: (u32, u32)) -> Option<GroupScissorRect> {
    if !viewport_is_valid(viewport) || !rect_has_finite_positive_area(bounds) {
        return None;
    }
    let (x, width) = clamp_scissor_axis(bounds.x, bounds.width, viewport.0)?;
    let (y, height) = clamp_scissor_axis(bounds.y, bounds.height, viewport.1)?;
    Some(GroupScissorRect {
        x,
        y,
        width,
        height,
    })
}

#[must_use]
pub fn isolated_target_byte_size(width: u32, height: u32) -> Option<usize> {
    usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(BYTES_PER_PIXEL)
}

#[must_use]
pub fn composite_group_layers(
    dst: PremulRgba,
    layers: &[PremulRgba],
    group_opacity: f32,
) -> PremulRgba {
    composite_isolated_group(dst, layers, Opacity(group_opacity))
}

pub struct IsolatedGroupTarget {
    pub width: u32,
    pub height: u32,
    pub byte_size: usize,
    pub in_use: bool,
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
}

#[derive(Default)]
pub struct IsolatedGroupTargetPool {
    targets: Vec<Option<IsolatedGroupTarget>>,
    allocated_bytes: usize,
    budget_bytes: usize,
}

impl std::fmt::Debug for IsolatedGroupTargetPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IsolatedGroupTargetPool")
            .field("target_count", &self.targets.len())
            .field("allocated_bytes", &self.allocated_bytes)
            .field("budget_bytes", &self.budget_bytes)
            .finish()
    }
}

impl IsolatedGroupTargetPool {
    #[must_use]
    pub const fn new() -> Self {
        Self::with_budget(MAX_ISOLATED_TARGET_BYTES_PER_OUTPUT)
    }

    #[must_use]
    pub const fn with_budget(budget_bytes: usize) -> Self {
        Self {
            targets: Vec::new(),
            allocated_bytes: 0,
            budget_bytes,
        }
    }

    #[must_use]
    pub const fn allocated_bytes(&self) -> usize {
        self.allocated_bytes
    }

    #[must_use]
    pub const fn budget_bytes(&self) -> usize {
        self.budget_bytes
    }

    #[must_use]
    pub fn can_allocate(&self, width: u32, height: u32) -> bool {
        let Some(bytes) = isolated_target_byte_size(width, height) else {
            return false;
        };
        if bytes == 0 {
            return false;
        }
        self.allocated_bytes
            .checked_add(bytes)
            .is_some_and(|total| total <= self.budget_bytes)
    }

    pub fn begin_frame(&mut self) {
        for slot in &mut self.targets {
            if let Some(target) = slot.as_mut() {
                target.in_use = false;
            }
        }
    }

    fn find_reusable_slot(&self, width: u32, height: u32) -> Option<usize> {
        self.targets.iter().position(
            |slot| matches!(slot, Some(t) if !t.in_use && t.width == width && t.height == height),
        )
    }

    fn evict_unused_for_bytes(&mut self, needed_bytes: usize) -> bool {
        while self
            .allocated_bytes
            .checked_add(needed_bytes)
            .is_none_or(|total| total > self.budget_bytes)
        {
            let Some(evict_idx) = self
                .targets
                .iter()
                .position(|slot| matches!(slot, Some(t) if !t.in_use))
            else {
                return false;
            };
            if let Some(evicted) = self.targets[evict_idx].take() {
                self.allocated_bytes = self.allocated_bytes.saturating_sub(evicted.byte_size);
            }
        }
        true
    }

    fn store_target(&mut self, target: IsolatedGroupTarget) -> usize {
        if let Some(idx) = self.targets.iter().position(Option::is_none) {
            self.targets[idx] = Some(target);
            return idx;
        }
        let idx = self.targets.len();
        self.targets.push(Some(target));
        idx
    }

    pub fn release_slot(&mut self, idx: usize) {
        if let Some(Some(target)) = self.targets.get_mut(idx) {
            target.in_use = false;
        }
    }

    pub fn acquire_slot(
        &mut self,
        device: &wgpu::Device,
        width: u32,
        height: u32,
    ) -> Option<usize> {
        let bytes = isolated_target_byte_size(width, height)?;
        if bytes == 0 || bytes > self.budget_bytes {
            return None;
        }
        if let Some(idx) = self.find_reusable_slot(width, height) {
            if let Some(target) = self.targets[idx].as_mut() {
                target.in_use = true;
            }
            return Some(idx);
        }
        if !self.evict_unused_for_bytes(bytes) {
            return None;
        }
        let next_total = self.allocated_bytes.checked_add(bytes)?;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-desktop-isolated-group"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let idx = self.store_target(IsolatedGroupTarget {
            width,
            height,
            byte_size: bytes,
            in_use: true,
            texture,
            view,
        });
        self.allocated_bytes = next_total;
        Some(idx)
    }

    #[must_use]
    pub fn get(&self, idx: usize) -> Option<&IsolatedGroupTarget> {
        self.targets.get(idx).and_then(Option::as_ref)
    }

    pub fn clear_for_reset(&mut self) {
        self.targets.clear();
        self.allocated_bytes = 0;
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct GroupCompositeUniform {
    viewport: [f32; 4],
    dst_rect: [f32; 4],
    uv_scale: [f32; 4],
}

const GROUP_COMPOSITE_WGSL: &str = r#"
struct GroupUniform {
    viewport: vec4<f32>,
    dst_rect: vec4<f32>,
    uv_scale: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: GroupUniform;
@group(0) @binding(1) var group_tex: texture_2d<f32>;
@group(0) @binding(2) var group_sampler: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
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
    let p = u.dst_rect.xy + c * u.dst_rect.zw;
    let vp = max(u.viewport.xy, vec2<f32>(1.0));
    let ndc = vec2<f32>((p.x / vp.x) * 2.0 - 1.0, 1.0 - (p.y / vp.y) * 2.0);
    var out: VsOut;
    out.pos = vec4<f32>(ndc, 0.0, 1.0);
    out.uv = c * u.uv_scale.xy;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let opacity = clamp(u.uv_scale.z, 0.0, 1.0);
    return textureSample(group_tex, group_sampler, in.uv) * opacity;
}
"#;

pub struct GroupCompositePipeline {
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GroupDrawParams {
    pub viewport: (u32, u32),
    pub dst_rect: WireRect,
    pub opacity: f32,
}

pub struct GroupDrawContext<'a> {
    pub device: &'a wgpu::Device,
    pub queue: &'a wgpu::Queue,
    pub src: &'a IsolatedGroupTarget,
    pub params: GroupDrawParams,
}

fn create_group_bgl(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    let uniform_size = std::mem::size_of::<GroupCompositeUniform>() as u64;
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("kylver-desktop-group-composite-bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(uniform_size),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    multisampled: false,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    })
}

fn create_group_render_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    shader: &wgpu::ShaderModule,
) -> wgpu::RenderPipeline {
    let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("kylver-desktop-group-composite-layout"),
        bind_group_layouts: &[Some(layout)],
        immediate_size: 0,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("kylver-desktop-group-composite-pipeline"),
        layout: Some(&pipeline_layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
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
    })
}

impl GroupCompositePipeline {
    pub fn new(device: &wgpu::Device) -> Result<Self, GpuError> {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kylver-desktop-group-composite-wgsl"),
            source: wgpu::ShaderSource::Wgsl(GROUP_COMPOSITE_WGSL.into()),
        });
        let bind_group_layout = create_group_bgl(device);
        let pipeline = create_group_render_pipeline(device, &bind_group_layout, &shader);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("kylver-desktop-group-composite-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..wgpu::SamplerDescriptor::default()
        });
        Ok(Self {
            pipeline,
            bind_group_layout,
            sampler,
        })
    }

    pub fn draw(&self, pass: &mut wgpu::RenderPass<'_>, ctx: GroupDrawContext<'_>) {
        let uniform = GroupCompositeUniform {
            viewport: [
                ctx.params.viewport.0 as f32,
                ctx.params.viewport.1 as f32,
                0.0,
                0.0,
            ],
            dst_rect: [
                ctx.params.dst_rect.x,
                ctx.params.dst_rect.y,
                ctx.params.dst_rect.width,
                ctx.params.dst_rect.height,
            ],
            uv_scale: [1.0, 1.0, ctx.params.opacity.clamp(0.0, 1.0), 0.0],
        };
        let buf = ctx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kylver-desktop-group-composite-uniform"),
            size: std::mem::size_of::<GroupCompositeUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        ctx.queue
            .write_buffer(&buf, 0, bytemuck::bytes_of(&uniform));
        let bg = ctx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kylver-desktop-group-composite-bg"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&ctx.src.view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &bg, &[]);
        pass.draw(0..4, 0..1);
    }
}
