// SPDX-License-Identifier: MIT

//! Command encoding and cached pipelines for capture blits.
use super::CapturePixelFormat;
use super::{
    CAPTURE_BLIT_WGSL, CaptureBlitPlan, CaptureBlitStrategy, CaptureCropRect, GpuError,
    HdrCaptureTonemapParams, VulkanHostContext,
};
use crate::dmabuf_bridge::{CaptureTargetAccessMode, ImportedCaptureTarget};
use bytemuck::{Pod, Zeroable};
use std::fmt;

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct CaptureBlitUniforms {
    crop_origin: [u32; 2],
    src_size: [u32; 2],
    flags: u32,
    sdr_oetf_mode: u32,
    _pad0: [u32; 2],
    hdr_params: [f32; 4],
}

const _: () = {
    assert!(size_of::<CaptureBlitUniforms>() == 48);
    assert!(size_of::<CaptureBlitUniforms>().is_multiple_of(16));
};

pub(super) struct CaptureBlitPipelines {
    bind_group_layout: wgpu::BindGroupLayout,
    uniform_buffer: wgpu::Buffer,
    pipeline_bgra8: wgpu::RenderPipeline,
    pipeline_rgba8: wgpu::RenderPipeline,
    pipeline_rgb10a2: wgpu::RenderPipeline,
    pipeline_rgba16f: wgpu::RenderPipeline,
}

impl fmt::Debug for CaptureBlitPipelines {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CaptureBlitPipelines")
            .finish_non_exhaustive()
    }
}

impl CaptureBlitPipelines {
    fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kylver-capture-blit-wgsl"),
            source: wgpu::ShaderSource::Wgsl(CAPTURE_BLIT_WGSL.into()),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kylver-capture-blit-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: std::num::NonZeroU64::new(std::mem::size_of::<
                            CaptureBlitUniforms,
                        >()
                            as u64),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("kylver-capture-blit-layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kylver-capture-blit-uniforms"),
            size: std::mem::size_of::<CaptureBlitUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let pipeline_bgra8 = create_capture_blit_pipeline(
            device,
            &pipeline_layout,
            &shader,
            (wgpu::TextureFormat::Bgra8Unorm, "kylver-capture-blit-bgra8"),
        );
        let pipeline_rgba8 = create_capture_blit_pipeline(
            device,
            &pipeline_layout,
            &shader,
            (wgpu::TextureFormat::Rgba8Unorm, "kylver-capture-blit-rgba8"),
        );

        let pipeline_rgb10a2 = create_capture_blit_pipeline(
            device,
            &pipeline_layout,
            &shader,
            (
                wgpu::TextureFormat::Rgb10a2Unorm,
                "kylver-capture-blit-rgb10a2",
            ),
        );
        let pipeline_rgba16f = create_capture_blit_pipeline(
            device,
            &pipeline_layout,
            &shader,
            (
                wgpu::TextureFormat::Rgba16Float,
                "kylver-capture-blit-rgba16f",
            ),
        );

        Self {
            bind_group_layout,
            uniform_buffer,
            pipeline_bgra8,
            pipeline_rgba8,
            pipeline_rgb10a2,
            pipeline_rgba16f,
        }
    }

    fn pipeline_for(&self, format: wgpu::TextureFormat) -> Result<&wgpu::RenderPipeline, GpuError> {
        match format {
            wgpu::TextureFormat::Bgra8Unorm => Ok(&self.pipeline_bgra8),
            wgpu::TextureFormat::Rgba8Unorm => Ok(&self.pipeline_rgba8),
            wgpu::TextureFormat::Rgb10a2Unorm => Ok(&self.pipeline_rgb10a2),
            wgpu::TextureFormat::Rgba16Float => Ok(&self.pipeline_rgba16f),
            other => Err(GpuError::DmabufImport(format!(
                "unsupported capture blit destination wgpu format {other:?}"
            ))),
        }
    }
}

fn create_capture_blit_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    (target_format, label): (wgpu::TextureFormat, &'static str),
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: None,
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: target_format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

pub(super) struct BlitCommands<'a> {
    pub(super) src_texture: &'a wgpu::Texture,
    pub(super) src_size: (u32, u32),
    pub(super) crop: CaptureCropRect,
    pub(super) dst_texture: &'a wgpu::Texture,
    pub(super) dst_view: &'a wgpu::TextureView,
    pub(super) dst_wgpu_format: wgpu::TextureFormat,
    pub(super) plan: CaptureBlitPlan,
    pub(super) hdr_tonemap: Option<HdrCaptureTonemapParams>,
}

impl BlitCommands<'_> {
    pub(super) fn encode(
        &self,
        ctx: &VulkanHostContext,
        cache: &mut Option<CaptureBlitPipelines>,
    ) -> Result<wgpu::CommandBuffer, GpuError> {
        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-capture-dmabuf-blit"),
            });
        self.encode_into(ctx, &mut encoder, cache, false)?;
        Ok(encoder.finish())
    }

    pub(super) fn encode_into(
        &self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        cache: &mut Option<CaptureBlitPipelines>,
        per_call_uniforms: bool,
    ) -> Result<(), GpuError> {
        match self.plan.strategy {
            CaptureBlitStrategy::DirectCopy => {
                self.copy(encoder);
                Ok(())
            }
            CaptureBlitStrategy::ShaderBlit => {
                let pipelines =
                    cache.get_or_insert_with(|| CaptureBlitPipelines::new(ctx.device()));
                self.draw(ctx, encoder, pipelines, per_call_uniforms)
            }
        }
    }

    fn copy(&self, encoder: &mut wgpu::CommandEncoder) {
        let crop = self.crop;
        encoder.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: self.src_texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: crop.x,
                    y: crop.y,
                    z: 0,
                },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyTextureInfo {
                texture: self.dst_texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d {
                width: crop.width,
                height: crop.height,
                depth_or_array_layers: 1,
            },
        );
    }

    fn draw(
        &self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        pipelines: &CaptureBlitPipelines,
        per_call_uniforms: bool,
    ) -> Result<(), GpuError> {
        let pipeline = pipelines.pipeline_for(self.dst_wgpu_format)?;
        let hdr = self.hdr_tonemap.unwrap_or_default();
        let sdr_white = crate::compositor::sanitize_positive(
            hdr.sdr_white_nits,
            kylver_tokens::hdr::DEFAULT_SDR_WHITE_NITS,
        );
        let source_max = crate::compositor::sanitize_positive(hdr.source_max_nits, sdr_white);
        let sdr_gamma =
            crate::compositor::sanitize_positive(hdr.sdr_oetf_gamma, 2.2).clamp(1.0, 10.0);
        let uniforms = CaptureBlitUniforms {
            crop_origin: [self.crop.x, self.crop.y],
            src_size: [self.src_size.0, self.src_size.1],
            flags: self.plan.shader_flags(),
            sdr_oetf_mode: hdr.sdr_oetf_mode,
            _pad0: [0; 2],
            hdr_params: [sdr_white, source_max, sdr_gamma, 0.0],
        };
        let uniform_bytes = bytemuck::bytes_of(&uniforms);
        let owned_uniform_buf = if per_call_uniforms {
            let buf = ctx.device().create_buffer(&wgpu::BufferDescriptor {
                label: Some("kylver-capture-blit-uniforms-once"),
                size: uniform_bytes.len() as u64,
                usage: wgpu::BufferUsages::UNIFORM,
                mapped_at_creation: true,
            });
            buf.slice(..)
                .get_mapped_range_mut()
                .map_err(|err| {
                    GpuError::Poll(format!("failed to map capture blit uniform buffer: {err}"))
                })?
                .copy_from_slice(uniform_bytes);
            buf.unmap();
            Some(buf)
        } else {
            ctx.queue()
                .write_buffer(&pipelines.uniform_buffer, 0, uniform_bytes);
            None
        };
        let bound_uniform = owned_uniform_buf
            .as_ref()
            .unwrap_or(&pipelines.uniform_buffer);

        let src_view = self
            .src_texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = ctx.device().create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kylver-capture-blit-bg"),
            layout: &pipelines.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: bound_uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&src_view),
                },
            ],
        });

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("kylver-capture-blit-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: self.dst_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
        pass.draw(0..3, 0..1);
        Ok(())
    }
}

pub(super) fn validate_target_layout(
    target: &ImportedCaptureTarget,
    plan: CaptureBlitPlan,
) -> Result<(), GpuError> {
    // Ensure the imported target's initial layout transition matches the selected strategy.
    let layout_matches = matches!(
        (plan.strategy, target.access_mode()),
        (
            CaptureBlitStrategy::DirectCopy,
            CaptureTargetAccessMode::CopyDst
        ) | (
            CaptureBlitStrategy::ShaderBlit,
            CaptureTargetAccessMode::RenderAttachment
        )
    );
    if !layout_matches {
        return Err(GpuError::DmabufImport(format!(
            "capture DMA-BUF target access mode {:?} does not match selected strategy {:?}",
            target.access_mode(),
            plan.strategy
        )));
    }
    Ok(())
}

pub(super) fn barrier_error(ctx: &VulkanHostContext, operation: &str) -> GpuError {
    if ctx.gpu_lost() {
        GpuError::DeviceLost
    } else {
        GpuError::DmabufImport(format!(
            "failed to encode Vulkan foreign-queue {operation} barrier for capture destination DMA-BUF"
        ))
    }
}

pub(super) fn validate_source_texture_for_blit(
    src_texture: &wgpu::Texture,
    src_format: wgpu::TextureFormat,
    src_size: (u32, u32),
) -> Result<(), GpuError> {
    if (src_texture.width(), src_texture.height()) != src_size {
        return Err(GpuError::InvalidDimensions {
            width: src_size.0,
            height: src_size.1,
        });
    }
    if src_texture.format() != src_format {
        return Err(GpuError::SurfacePresent(format!(
            "capture source texture format mismatch: declared {src_format:?}, actual {:?}",
            src_texture.format()
        )));
    }
    if src_format != wgpu::TextureFormat::Rgba16Float {
        let _ = CapturePixelFormat::from_wgpu_format(src_format)?;
    }
    Ok(())
}
