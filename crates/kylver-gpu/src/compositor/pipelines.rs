// SPDX-License-Identifier: MIT

use crate::wgpu;
use std::num::NonZeroU64;

use super::hdr_output::HDR_OUTPUT_WGSL;
use super::hdr_output::HdrOutputUniforms;
use super::hdr_uniforms::HdrQuadUniforms;
use super::{COLOR_MATRIX_WGSL, ColorMatrixUniforms, SCENE_WGSL};

pub(super) struct ShaderSpec {
    source: &'static str,
    size: u64,
    visibility: wgpu::ShaderStages,
    filter: wgpu::FilterMode,
    shader_label: &'static str,
    uniform_layout_label: &'static str,
    texture_layout_label: &'static str,
    lut_layout_label: Option<&'static str>,
    pipeline_layout_label: &'static str,
    sampler_label: &'static str,
    slab_label: &'static str,
    uniform_group_label: &'static str,
}

pub(super) const SCENE: ShaderSpec = ShaderSpec {
    source: SCENE_WGSL,
    size: size_of::<HdrQuadUniforms>() as u64,
    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
    filter: wgpu::FilterMode::Linear,
    shader_label: "kylver-scene-wgsl",
    uniform_layout_label: "kylver-scene-uniform-bgl",
    texture_layout_label: "kylver-scene-texture-bgl",
    lut_layout_label: None,
    pipeline_layout_label: "kylver-scene-pipeline-layout",
    sampler_label: "kylver-scene-linear-sampler",
    slab_label: "kylver-scene-uniform-slab",
    uniform_group_label: "kylver-scene-uniform-bg",
};

pub(super) const COLOR_MATRIX: ShaderSpec = ShaderSpec {
    source: COLOR_MATRIX_WGSL,
    size: size_of::<ColorMatrixUniforms>() as u64,
    visibility: wgpu::ShaderStages::FRAGMENT,
    filter: wgpu::FilterMode::Nearest,
    shader_label: "kylver-color-matrix-wgsl",
    uniform_layout_label: "kylver-color-matrix-uniform-bgl",
    texture_layout_label: "kylver-color-matrix-texture-bgl",
    lut_layout_label: None,
    pipeline_layout_label: "kylver-color-matrix-pipeline-layout",
    sampler_label: "kylver-color-matrix-nearest-sampler",
    slab_label: "kylver-color-matrix-uniform-slab",
    uniform_group_label: "kylver-color-matrix-uniform-bg",
};

pub(super) const HDR_OUTPUT: ShaderSpec = ShaderSpec {
    source: HDR_OUTPUT_WGSL,
    size: size_of::<HdrOutputUniforms>() as u64,
    visibility: wgpu::ShaderStages::FRAGMENT,
    filter: wgpu::FilterMode::Linear,
    shader_label: "kylver-hdr-output-wgsl",
    uniform_layout_label: "kylver-hdr-output-uniform-bgl",
    texture_layout_label: "kylver-hdr-output-texture-bgl",
    lut_layout_label: Some("kylver-hdr-output-lut-bgl"),
    pipeline_layout_label: "kylver-hdr-output-pipeline-layout",
    sampler_label: "kylver-hdr-output-linear-sampler",
    slab_label: "kylver-hdr-output-uniform-slab",
    uniform_group_label: "kylver-hdr-output-uniform-bg",
};

pub(super) struct PipelineBindings {
    pipeline_layout: wgpu::PipelineLayout,
    shader: wgpu::ShaderModule,
    uniform_bind_layout: wgpu::BindGroupLayout,
    texture_bind_layout: wgpu::BindGroupLayout,
    lut_bind_layout: Option<wgpu::BindGroupLayout>,
    sampler: wgpu::Sampler,
    lut_sampler: Option<wgpu::Sampler>,
    spec: &'static ShaderSpec,
    pub(super) stride: u64,
}

impl ShaderSpec {
    pub(super) fn bindings(&'static self, device: &wgpu::Device) -> PipelineBindings {
        let min_align = u64::from(device.limits().min_uniform_buffer_offset_alignment.max(1));
        let uniform_stride = align_up(self.size, min_align);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(self.shader_label),
            source: wgpu::ShaderSource::Wgsl(self.source.into()),
        });

        let uniform_bind_layout = self.uniform_layout(device);
        let texture_bind_layout = self.texture_layout(device);
        let lut_bind_layout = self.lut_layout_label.map(|label| lut_layout(device, label));
        let pipeline_layout = if let Some(lut_bgl) = lut_bind_layout.as_ref() {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(self.pipeline_layout_label),
                bind_group_layouts: &[
                    Some(&uniform_bind_layout),
                    Some(&texture_bind_layout),
                    Some(lut_bgl),
                ],
                immediate_size: 0,
            })
        } else {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(self.pipeline_layout_label),
                bind_group_layouts: &[Some(&uniform_bind_layout), Some(&texture_bind_layout)],
                immediate_size: 0,
            })
        };

        let sampler = create_clamped_sampler(device, self.sampler_label, self.filter);
        let lut_sampler = lut_bind_layout.as_ref().map(|_| {
            create_clamped_sampler(
                device,
                "kylver-hdr-output-lut-linear-sampler",
                wgpu::FilterMode::Linear,
            )
        });

        PipelineBindings {
            pipeline_layout,
            shader,
            uniform_bind_layout,
            texture_bind_layout,
            lut_bind_layout,
            sampler,
            lut_sampler,
            spec: self,
            stride: uniform_stride,
        }
    }

    fn uniform_layout(&self, device: &wgpu::Device) -> wgpu::BindGroupLayout {
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some(self.uniform_layout_label),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: self.visibility,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: NonZeroU64::new(self.size),
                },
                count: None,
            }],
        })
    }

    fn texture_layout(&self, device: &wgpu::Device) -> wgpu::BindGroupLayout {
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some(self.texture_layout_label),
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
}

pub(super) enum PipelineKind {
    Scene,
    // Scissored clears replace even transparent pixels inside a Load pass.
    Clear,
    ColorMatrix,
    HdrOutput,
}

impl PipelineBindings {
    pub(super) fn create_icc_resources(
        &self,
        device: &wgpu::Device,
    ) -> (wgpu::PipelineLayout, wgpu::BindGroupLayout, wgpu::Sampler) {
        let icc_bgl = lut_layout(device, "kylver-scene-hdr-icc-bgl");
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("kylver-scene-hdr-pipeline-layout"),
            bind_group_layouts: &[
                Some(&self.uniform_bind_layout),
                Some(&self.texture_bind_layout),
                Some(&icc_bgl),
            ],
            immediate_size: 0,
        });
        let sampler = create_clamped_sampler(
            device,
            "kylver-scene-hdr-icc-linear-sampler",
            wgpu::FilterMode::Linear,
        );
        (layout, icc_bgl, sampler)
    }

    pub(super) fn create_pipeline(
        &self,
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        kind: PipelineKind,
    ) -> wgpu::RenderPipeline {
        self.create_pipeline_with_layout(device, &self.shader, &self.pipeline_layout, format, kind)
    }

    pub(super) fn create_pipeline_with_shader(
        &self,
        device: &wgpu::Device,
        shader: &wgpu::ShaderModule,
        format: wgpu::TextureFormat,
        kind: PipelineKind,
    ) -> wgpu::RenderPipeline {
        self.create_pipeline_with_layout(device, shader, &self.pipeline_layout, format, kind)
    }

    pub(super) fn create_pipeline_with_layout(
        &self,
        device: &wgpu::Device,
        shader: &wgpu::ShaderModule,
        pipeline_layout: &wgpu::PipelineLayout,
        format: wgpu::TextureFormat,
        kind: PipelineKind,
    ) -> wgpu::RenderPipeline {
        let (label, blend) = match kind {
            PipelineKind::Scene => (
                "kylver-scene-compositor-pipeline",
                Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            ),
            PipelineKind::Clear => (
                "kylver-scene-compositor-clear-pipeline",
                Some(wgpu::BlendState::REPLACE),
            ),
            PipelineKind::ColorMatrix => ("kylver-color-matrix-pipeline", None),
            PipelineKind::HdrOutput => ("kylver-hdr-output-pipeline", None),
        };
        let (vs, fs, primitive) = match kind {
            PipelineKind::ColorMatrix => (
                "vs_color_matrix",
                "fs_color_matrix",
                wgpu::PrimitiveState::default(),
            ),
            PipelineKind::HdrOutput => ("vs_main", "fs_main", wgpu::PrimitiveState::default()),
            PipelineKind::Scene | PipelineKind::Clear => (
                "vs_main",
                "fs_main",
                wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
            ),
        };
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(pipeline_layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some(vs),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },

            primitive,
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some(fs),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        })
    }

    pub(super) fn uniform_slab(
        &self,
        device: &wgpu::Device,
        capacity: usize,
    ) -> (wgpu::Buffer, wgpu::BindGroup) {
        let total_bytes = self.stride.saturating_mul((capacity as u64).max(1));
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(self.spec.slab_label),
            size: total_bytes,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(self.spec.uniform_group_label),
            layout: &self.uniform_bind_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &buffer,
                    offset: 0,
                    size: NonZeroU64::new(self.spec.size),
                }),
            }],
        });
        (buffer, bind_group)
    }

    pub(super) fn texture_group(
        &self,
        device: &wgpu::Device,
        view: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kylver-scene-texture-bg"),
            layout: &self.texture_bind_layout,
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

    pub(super) fn lut_group(
        &self,
        device: &wgpu::Device,
        lut_3d_view: &wgpu::TextureView,
        shaper_1d_view: &wgpu::TextureView,
    ) -> Option<wgpu::BindGroup> {
        let layout = self.lut_bind_layout.as_ref()?;
        let sampler = self.lut_sampler.as_ref()?;
        Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kylver-hdr-output-lut-bg"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(lut_3d_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(shaper_1d_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(sampler),
                },
            ],
        }))
    }
}

fn create_clamped_sampler(
    device: &wgpu::Device,
    label: &'static str,
    filter: wgpu::FilterMode,
) -> wgpu::Sampler {
    device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some(label),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        mag_filter: filter,
        min_filter: filter,
        mipmap_filter: wgpu::MipmapFilterMode::Nearest,
        ..Default::default()
    })
}

fn lut_layout(device: &wgpu::Device, label: &'static str) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some(label),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D3,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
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

const fn align_up(value: u64, alignment: u64) -> u64 {
    let rem = value % alignment;
    if rem == 0 {
        value
    } else {
        value + (alignment - rem)
    }
}
