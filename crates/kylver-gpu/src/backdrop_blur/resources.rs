// SPDX-License-Identifier: MIT

//! Device objects shared across regions, per-format pipelines and scratch storage.
use super::plan::BlurUniforms;
use super::{
    BLUR_SHADER_WGSL, HashMap, MAX_CACHED_SOURCE_BIND_GROUPS, UNIFORM_RING_SLOTS, VulkanHostContext,
};

pub(super) struct FormatPipelines {
    pub(super) blur_pipeline: wgpu::RenderPipeline,
    pub(super) composite_pipeline: wgpu::RenderPipeline,
    pub(super) shadow_pipeline: wgpu::RenderPipeline,
}

pub(super) struct CachedSourceBindGroup {
    source_id: u64,
    generation: u64,
    pub(super) bind_group: wgpu::BindGroup,
}

pub(super) struct SharedResources {
    shader: wgpu::ShaderModule,
    sampler: wgpu::Sampler,
    uniform_bgl: wgpu::BindGroupLayout,
    min_uniform_binding_size: Option<wgpu::BufferSize>,
    texture_bgl: wgpu::BindGroupLayout,
    textured_pipeline_layout: wgpu::PipelineLayout,
    shadow_pipeline_layout: wgpu::PipelineLayout,
    uniform_buffer: wgpu::Buffer,
    pub(super) uniform_bind_group: wgpu::BindGroup,
    pub(super) uniform_stride: u32,
    uniform_slot_count: u32,
    next_uniform_slot: u32,
    pub(super) uniform_buffer_allocations: u64,
    uniform_staging: Vec<u8>,
    pub(super) source_bind_groups: Vec<CachedSourceBindGroup>,
    pub(super) source_bind_group_allocations: u64,
    pub(super) pipelines: HashMap<wgpu::TextureFormat, FormatPipelines>,
}

pub(super) struct ScratchTargets {
    // Declare bind groups and views before their backing textures so dependent resources drop first.
    pub(super) bind_group_a: wgpu::BindGroup,
    pub(super) bind_group_b: wgpu::BindGroup,
    pub(super) view_a: wgpu::TextureView,
    pub(super) view_b: wgpu::TextureView,
    _tex_a: wgpu::Texture,
    _tex_b: wgpu::Texture,
    pub(super) width: u32,
    pub(super) height: u32,
    format: wgpu::TextureFormat,
}

fn uniform_layout(
    device: &wgpu::Device,
    min_binding_size: Option<wgpu::BufferSize>,
) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("kylver-backdrop-blur-uniform-bgl"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: true,
                min_binding_size,
            },
            count: None,
        }],
    })
}

fn texture_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("kylver-backdrop-blur-texture-bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    })
}

fn linear_sampler(device: &wgpu::Device) -> wgpu::Sampler {
    device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("kylver-backdrop-blur-sampler"),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::MipmapFilterMode::Nearest,
        ..Default::default()
    })
}

impl SharedResources {
    pub(super) fn new(ctx: &VulkanHostContext) -> Self {
        let device = ctx.device();
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kylver-backdrop-blur-wgsl"),
            source: wgpu::ShaderSource::Wgsl(BLUR_SHADER_WGSL.into()),
        });

        let sampler = linear_sampler(device);
        let uniform_size =
            u64::try_from(size_of::<BlurUniforms>()).expect("BlurUniforms size fits in u64");
        let min_binding_size = wgpu::BufferSize::new(uniform_size);

        let uniform_bgl = uniform_layout(device, min_binding_size);
        let texture_bgl = texture_layout(device);
        let textured_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("kylver-backdrop-blur-textured-layout"),
                bind_group_layouts: &[Some(&uniform_bgl), Some(&texture_bgl)],
                immediate_size: 0,
            });

        let shadow_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("kylver-backdrop-blur-shadow-layout"),
                bind_group_layouts: &[Some(&uniform_bgl)],
                immediate_size: 0,
            });

        let alignment = device.limits().min_uniform_buffer_offset_alignment.max(64);
        let raw_size = u32::try_from(size_of::<BlurUniforms>()).expect("uniform size fits u32");
        let uniform_stride = raw_size.div_ceil(alignment) * alignment;
        let buffer_bytes = u64::from(uniform_stride) * u64::from(UNIFORM_RING_SLOTS);

        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kylver-backdrop-blur-uniform-ring"),
            size: buffer_bytes,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let uniform_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kylver-backdrop-blur-uniform-bg"),
            layout: &uniform_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &uniform_buffer,
                    offset: 0,
                    size: min_binding_size,
                }),
            }],
        });

        Self {
            shader,
            sampler,
            uniform_bgl,
            min_uniform_binding_size: min_binding_size,
            texture_bgl,
            textured_pipeline_layout,
            shadow_pipeline_layout,
            uniform_buffer,
            uniform_bind_group,
            uniform_stride,
            uniform_slot_count: UNIFORM_RING_SLOTS,
            next_uniform_slot: 0,
            uniform_buffer_allocations: 1,
            uniform_staging: Vec::with_capacity((uniform_stride as usize) * 4),
            source_bind_groups: Vec::new(),
            source_bind_group_allocations: 0,
            pipelines: HashMap::new(),
        }
    }

    pub(super) fn ensure_format_pipelines(
        &mut self,
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
    ) {
        if self.pipelines.contains_key(&format) {
            return;
        }

        let create = |label, layout, entry_point, blend| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module: &self.shader,
                    entry_point: Some("vs_fullscreen"),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &self.shader,
                    entry_point: Some(entry_point),
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let blend = Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING);
        let blur_pipeline = create(
            "kylver-backdrop-blur-separable",
            &self.textured_pipeline_layout,
            "fs_blur",
            None,
        );
        let composite_pipeline = create(
            "kylver-backdrop-blur-composite",
            &self.textured_pipeline_layout,
            "fs_composite",
            blend,
        );
        let shadow_pipeline = create(
            "kylver-backdrop-blur-shadow",
            &self.shadow_pipeline_layout,
            "fs_shadow",
            blend,
        );
        self.pipelines.insert(
            format,
            FormatPipelines {
                blur_pipeline,
                composite_pipeline,
                shadow_pipeline,
            },
        );
    }

    pub(super) fn begin_frame(&mut self) {
        self.next_uniform_slot = 0;
    }

    fn grow_uniform_buffer(&mut self, device: &wgpu::Device, min_slots: u32) {
        let new_slot_count = self
            .uniform_slot_count
            .saturating_mul(2)
            .max(min_slots)
            .max(UNIFORM_RING_SLOTS);
        let buffer_bytes = u64::from(self.uniform_stride) * u64::from(new_slot_count);

        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kylver-backdrop-blur-uniform-ring"),
            size: buffer_bytes,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let uniform_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kylver-backdrop-blur-uniform-bg"),
            layout: &self.uniform_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &uniform_buffer,
                    offset: 0,
                    size: self.min_uniform_binding_size,
                }),
            }],
        });

        self.uniform_buffer = uniform_buffer;
        self.uniform_bind_group = uniform_bind_group;
        self.uniform_slot_count = new_slot_count;
        self.next_uniform_slot = 0;
        self.uniform_buffer_allocations = self.uniform_buffer_allocations.saturating_add(1);
    }

    /// Writes `uniforms` into contiguous dynamic uniform slots in **one** `queue.write_buffer`
    /// call, growing the uniform ring buffer cleanly if needed without clobbering earlier passes.
    /// Returns the byte offset of `uniforms[0]`; slot `k` lives at `base_offset + k * stride`.
    pub(super) fn write_uniform_batch(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        uniforms: &[BlurUniforms],
    ) -> u32 {
        let count = u32::try_from(uniforms.len()).expect("uniform batch fits u32");
        if self.next_uniform_slot.saturating_add(count) > self.uniform_slot_count {
            self.grow_uniform_buffer(device, count);
        }
        let base_slot = self.next_uniform_slot;
        self.next_uniform_slot = base_slot.saturating_add(count);

        let stride = self.uniform_stride as usize;
        self.uniform_staging.clear();
        for u in uniforms {
            let start = self.uniform_staging.len();
            self.uniform_staging
                .extend_from_slice(bytemuck::bytes_of(u));
            self.uniform_staging.resize(start + stride, 0);
        }

        let base_offset = base_slot * self.uniform_stride;
        queue.write_buffer(
            &self.uniform_buffer,
            u64::from(base_offset),
            &self.uniform_staging,
        );
        base_offset
    }

    pub(super) fn create_texture_bind_group(
        &self,
        device: &wgpu::Device,
        view: &wgpu::TextureView,
        label: &'static str,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(label),
            layout: &self.texture_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        })
    }

    /// Returns the index into [`Self::source_bind_groups`] for `(source_id, generation)`,
    /// creating or refreshing the cached `wgpu::BindGroup` only on miss or generation change.
    pub(super) fn get_or_create_cached_source_bind_group(
        &mut self,
        device: &wgpu::Device,
        (source_id, generation): (u64, u64),
        view: &wgpu::TextureView,
    ) -> usize {
        if let Some(idx) = self
            .source_bind_groups
            .iter()
            .position(|entry| entry.source_id == source_id)
        {
            if self.source_bind_groups[idx].generation != generation {
                let bg =
                    self.create_texture_bind_group(device, view, "kylver-backdrop-blur-scene-bg");
                self.source_bind_groups[idx].generation = generation;
                self.source_bind_groups[idx].bind_group = bg;
                self.source_bind_group_allocations =
                    self.source_bind_group_allocations.saturating_add(1);
            }
            return idx;
        }

        if self.source_bind_groups.len() >= MAX_CACHED_SOURCE_BIND_GROUPS {
            self.source_bind_groups.remove(0);
        }
        let bg = self.create_texture_bind_group(device, view, "kylver-backdrop-blur-scene-bg");
        self.source_bind_group_allocations = self.source_bind_group_allocations.saturating_add(1);
        let idx = self.source_bind_groups.len();
        self.source_bind_groups.push(CachedSourceBindGroup {
            source_id,
            generation,
            bind_group: bg,
        });
        idx
    }
}

impl ScratchTargets {
    pub(super) fn new(
        device: &wgpu::Device,
        shared: &SharedResources,
        (width, height): (u32, u32),
        format: wgpu::TextureFormat,
    ) -> Self {
        let desc_a = wgpu::TextureDescriptor {
            label: Some("kylver-backdrop-blur-scratch-a"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        };
        let desc_b = wgpu::TextureDescriptor {
            label: Some("kylver-backdrop-blur-scratch-b"),
            ..desc_a
        };

        let tex_a = device.create_texture(&desc_a);
        let tex_b = device.create_texture(&desc_b);
        let view_a = tex_a.create_view(&wgpu::TextureViewDescriptor::default());
        let view_b = tex_b.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group_a =
            shared.create_texture_bind_group(device, &view_a, "kylver-backdrop-blur-scratch-a-bg");
        let bind_group_b =
            shared.create_texture_bind_group(device, &view_b, "kylver-backdrop-blur-scratch-b-bg");

        Self {
            bind_group_a,
            bind_group_b,
            view_a,
            view_b,
            _tex_a: tex_a,
            _tex_b: tex_b,
            width,
            height,
            format,
        }
    }

    pub(super) fn matches(&self, width: u32, height: u32, format: wgpu::TextureFormat) -> bool {
        self.width == width && self.height == height && self.format == format
    }
}
