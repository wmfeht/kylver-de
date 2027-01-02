// SPDX-License-Identifier: MIT

use std::num::NonZeroU64;

use crate::device::VulkanHostContext;
use crate::error::GpuError;
use crate::wgpu;
use rune::render::OFFSCREEN_FORMAT;

use super::shader::{DESKTOP_MESH_WGSL, MeshCellUniform};

const INITIAL_CELL_SLOTS: usize = 64;

pub struct DesktopMeshPipeline {
    pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    uniform_buffer: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    staged_cells: Vec<MeshCellUniform>,
    stride: u64,
    capacity: usize,
    slot_cursor: usize,
}

impl std::fmt::Debug for DesktopMeshPipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DesktopMeshPipeline")
            .field("capacity", &self.capacity)
            .field("slot_cursor", &self.slot_cursor)
            .finish_non_exhaustive()
    }
}

impl DesktopMeshPipeline {
    pub fn new(device: &wgpu::Device) -> Result<Self, GpuError> {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kylver-desktop-mesh-wgsl"),
            source: wgpu::ShaderSource::Wgsl(DESKTOP_MESH_WGSL.into()),
        });
        let uniform_size = std::mem::size_of::<MeshCellUniform>() as u64;
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kylver-desktop-mesh-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: NonZeroU64::new(uniform_size),
                },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("kylver-desktop-mesh-layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kylver-desktop-mesh-pipeline"),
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
                topology: wgpu::PrimitiveTopology::TriangleList,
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
            Self::create_slab(device, &bind_group_layout, stride, INITIAL_CELL_SLOTS);
        Ok(Self {
            pipeline,
            bind_group_layout,
            uniform_buffer,
            bind_group,
            staged_cells: Vec::with_capacity(INITIAL_CELL_SLOTS),
            stride,
            capacity: INITIAL_CELL_SLOTS,
            slot_cursor: 0,
        })
    }

    pub fn begin_frame(&mut self) {
        self.staged_cells.clear();
        self.slot_cursor = 0;
    }

    fn create_slab(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        stride: u64,
        capacity: usize,
    ) -> (wgpu::Buffer, wgpu::BindGroup) {
        let uniform_size = std::mem::size_of::<MeshCellUniform>() as u64;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kylver-desktop-mesh-uniform-slab"),
            size: stride.saturating_mul(capacity as u64),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kylver-desktop-mesh-bg"),
            layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &buffer,
                    offset: 0,
                    size: NonZeroU64::new(uniform_size),
                }),
            }],
        });
        (buffer, bg)
    }

    fn ensure_capacity(&mut self, device: &wgpu::Device, needed: usize) -> bool {
        if needed <= self.capacity {
            return false;
        }
        let next_cap = needed.next_power_of_two().max(INITIAL_CELL_SLOTS);
        let (buffer, bg) =
            Self::create_slab(device, &self.bind_group_layout, self.stride, next_cap);
        self.uniform_buffer = buffer;
        self.bind_group = bg;
        self.capacity = next_cap;
        true
    }

    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    #[must_use]
    pub fn staged_count(&self) -> usize {
        self.staged_cells.len()
    }

    fn write_cell_range(&self, queue: &wgpu::Queue, start_slot: usize, cells: &[MeshCellUniform]) {
        for (i, cell) in cells.iter().enumerate() {
            let offset = ((start_slot + i) as u64).saturating_mul(self.stride);
            queue.write_buffer(&self.uniform_buffer, offset, bytemuck::bytes_of(cell));
        }
    }

    pub fn upload_cells(
        &mut self,
        ctx: &VulkanHostContext,
        cells: &[MeshCellUniform],
    ) -> std::ops::Range<usize> {
        if cells.is_empty() {
            return self.slot_cursor..self.slot_cursor;
        }
        let base_slot = self.slot_cursor;
        let needed = base_slot.saturating_add(cells.len());
        let reallocated = self.ensure_capacity(ctx.device(), needed);
        self.staged_cells.extend_from_slice(cells);
        let queue = ctx.queue();
        // Re-upload prior frame entries on reallocation so earlier slot ranges stay valid.
        if reallocated {
            self.write_cell_range(queue, 0, &self.staged_cells);
        } else {
            self.write_cell_range(queue, base_slot, cells);
        }
        self.slot_cursor = needed;
        base_slot..needed
    }

    pub fn draw_range(&self, pass: &mut wgpu::RenderPass<'_>, slots: std::ops::Range<usize>) {
        if slots.is_empty() {
            return;
        }
        pass.set_pipeline(&self.pipeline);
        for slot in slots {
            if slot >= self.capacity {
                break;
            }
            let Ok(offset) = u32::try_from((slot as u64).saturating_mul(self.stride)) else {
                break;
            };
            pass.set_bind_group(0, &self.bind_group, &[offset]);
            pass.draw(0..6, 0..1);
        }
    }
}
