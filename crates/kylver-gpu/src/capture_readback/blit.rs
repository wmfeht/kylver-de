// SPDX-License-Identifier: MIT

use super::CapturePixelFormat;
use super::{
    CAPTURE_BLIT_WGSL, CaptureBlitPlan, CaptureBlitStrategy, CaptureCropRect, GpuError,
    HdrCaptureTonemapParams, VulkanHostContext,
};
use crate::dmabuf_bridge::{CaptureTargetContents, ImportedCaptureTarget};
use crate::wgpu;
use bytemuck::{Pod, Zeroable};
use std::fmt;
use std::num::NonZeroU64;
use std::sync::Arc;

pub(super) const UNIFORM_RING_SLOTS: usize = 16;
const UNIFORM_SLOT_STRIDE: u64 = 256;

#[derive(Debug)]
pub(super) struct UniformRingLease {
    _token: Arc<()>,
}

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
    assert!(size_of::<CaptureBlitUniforms>() as u64 <= UNIFORM_SLOT_STRIDE);
};

pub(super) struct CaptureBlitPipelines {
    bind_group_layout: wgpu::BindGroupLayout,
    uniform_ring: wgpu::Buffer,
    // Each slot holds a unique Arc control block; strong_count == 1 means no live blit holds it.
    uniform_slot_tokens: [Arc<()>; UNIFORM_RING_SLOTS],
    next_uniform_slot: usize,
    pipeline_bgra8: wgpu::RenderPipeline,
    pipeline_rgba8: wgpu::RenderPipeline,
    pipeline_rgb10a2: wgpu::RenderPipeline,
    pipeline_rgba16f: wgpu::RenderPipeline,
}

impl fmt::Debug for CaptureBlitPipelines {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CaptureBlitPipelines")
            .field("next_uniform_slot", &self.next_uniform_slot)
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
                        min_binding_size: NonZeroU64::new(size_of::<CaptureBlitUniforms>() as u64),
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

        let uniform_ring = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kylver-capture-blit-uniform-ring"),
            size: (UNIFORM_RING_SLOTS as u64) * UNIFORM_SLOT_STRIDE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let uniform_slot_tokens = std::array::from_fn(|_| Arc::new(()));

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
            uniform_ring,
            uniform_slot_tokens,
            next_uniform_slot: 0,
            pipeline_bgra8,
            pipeline_rgba8,
            pipeline_rgb10a2,
            pipeline_rgba16f,
        }
    }

    fn acquire_uniform_slot(&mut self) -> Option<(usize, UniformRingLease)> {
        for offset in 0..UNIFORM_RING_SLOTS {
            let idx = (self.next_uniform_slot + offset) % UNIFORM_RING_SLOTS;
            if Arc::strong_count(&self.uniform_slot_tokens[idx]) == 1 {
                self.next_uniform_slot = (idx + 1) % UNIFORM_RING_SLOTS;
                return Some((
                    idx,
                    UniformRingLease {
                        _token: Arc::clone(&self.uniform_slot_tokens[idx]),
                    },
                ));
            }
        }
        None
    }

    #[cfg(test)]
    pub(super) fn leased_uniform_slots(&self) -> usize {
        self.uniform_slot_tokens
            .iter()
            .filter(|token| Arc::strong_count(token) > 1)
            .count()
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

pub(super) const fn capture_blit_load_op(
    contents: CaptureTargetContents,
) -> wgpu::LoadOp<wgpu::Color> {
    match contents {
        CaptureTargetContents::Discard => wgpu::LoadOp::Clear(wgpu::Color::BLACK),
        CaptureTargetContents::Preserve => wgpu::LoadOp::Load,
    }
}

fn create_per_call_uniform_buffer(
    ctx: &VulkanHostContext,
    uniform_bytes: &[u8],
) -> Result<wgpu::Buffer, GpuError> {
    let buf = ctx.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some("kylver-capture-blit-uniforms-once"),
        size: uniform_bytes.len() as u64,
        usage: wgpu::BufferUsages::UNIFORM,
        mapped_at_creation: true,
    });
    buf.slice(..)
        .get_mapped_range_mut()
        .map_err(|err| GpuError::Poll(format!("failed to map capture blit uniform buffer: {err}")))?
        .copy_from_slice(uniform_bytes);
    buf.unmap();
    Ok(buf)
}

pub(super) struct BlitCommands<'a> {
    pub(super) src_texture: &'a wgpu::Texture,
    pub(super) src_size: (u32, u32),
    pub(super) crop: CaptureCropRect,
    pub(super) dst_texture: &'a wgpu::Texture,
    pub(super) dst_view: &'a wgpu::TextureView,
    pub(super) dst_wgpu_format: wgpu::TextureFormat,
    pub(super) plan: CaptureBlitPlan,
    pub(super) contents: CaptureTargetContents,
    pub(super) hdr_tonemap: Option<HdrCaptureTonemapParams>,
}

impl BlitCommands<'_> {
    pub(super) fn encode_into(
        &self,
        ctx: &VulkanHostContext,
        encoder: &mut wgpu::CommandEncoder,
        cache: &mut Option<CaptureBlitPipelines>,
        per_call_uniforms: bool,
    ) -> Result<Option<UniformRingLease>, GpuError> {
        match self.plan.strategy {
            CaptureBlitStrategy::DirectCopy => {
                self.copy(encoder);
                Ok(None)
            }
            CaptureBlitStrategy::ShaderBlit => {
                let pipelines =
                    cache.get_or_insert_with(|| CaptureBlitPipelines::new(ctx.device()));
                self.draw(ctx, encoder, pipelines, per_call_uniforms)
            }
        }
    }

    fn build_uniforms(&self) -> CaptureBlitUniforms {
        let hdr = self.hdr_tonemap.unwrap_or_default();
        let sdr_white = crate::compositor::sanitize_positive(
            hdr.sdr_white_nits,
            kylver_tokens::hdr::DEFAULT_SDR_WHITE_NITS,
        );
        let source_max = crate::compositor::sanitize_positive(hdr.source_max_nits, sdr_white);
        let sdr_gamma =
            crate::compositor::sanitize_positive(hdr.sdr_oetf_gamma, 2.2).clamp(1.0, 10.0);
        CaptureBlitUniforms {
            crop_origin: [self.crop.x, self.crop.y],
            src_size: [self.src_size.0, self.src_size.1],
            flags: self.plan.shader_flags(),
            sdr_oetf_mode: hdr.sdr_oetf_mode,
            _pad0: [0; 2],
            hdr_params: [sdr_white, source_max, sdr_gamma, 0.0],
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
        pipelines: &mut CaptureBlitPipelines,
        per_call_uniforms: bool,
    ) -> Result<Option<UniformRingLease>, GpuError> {
        let _ = pipelines.pipeline_for(self.dst_wgpu_format)?;
        let uniforms = self.build_uniforms();
        let uniform_bytes = bytemuck::bytes_of(&uniforms);
        let ring_slot = if per_call_uniforms {
            None
        } else {
            pipelines.acquire_uniform_slot()
        };
        let pipeline = pipelines.pipeline_for(self.dst_wgpu_format)?;
        let (owned_uniform_buf, uniform_binding, lease) = match ring_slot {
            Some((slot_idx, lease)) => {
                let offset = (slot_idx as u64) * UNIFORM_SLOT_STRIDE;
                ctx.queue()
                    .write_buffer(&pipelines.uniform_ring, offset, uniform_bytes);
                let binding = wgpu::BufferBinding {
                    buffer: &pipelines.uniform_ring,
                    offset,
                    size: NonZeroU64::new(uniform_bytes.len() as u64),
                };
                (None, Some(binding), Some(lease))
            }
            None => (
                Some(create_per_call_uniform_buffer(ctx, uniform_bytes)?),
                None,
                None,
            ),
        };
        let bound_uniform = match (uniform_binding, owned_uniform_buf.as_ref()) {
            (Some(binding), _) => wgpu::BindingResource::Buffer(binding),
            (None, Some(buf)) => buf.as_entire_binding(),
            (None, None) => {
                return Err(GpuError::Poll(
                    "capture blit uniform buffer missing after allocation".to_owned(),
                ));
            }
        };

        let src_view = self
            .src_texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = ctx.device().create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kylver-capture-blit-bg"),
            layout: &pipelines.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: bound_uniform,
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
                    load: capture_blit_load_op(self.contents),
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
        Ok(lease)
    }
}

pub(super) fn validate_target_layout(
    target: &ImportedCaptureTarget,
    plan: CaptureBlitPlan,
) -> Result<(), GpuError> {
    let for_copy_dst = plan.strategy == CaptureBlitStrategy::DirectCopy;
    if !target.supports_strategy(for_copy_dst) {
        return Err(GpuError::DmabufImport(format!(
            "capture DMA-BUF target capabilities (copy_dst={}, render_attachment={}) do not support selected strategy {:?}",
            target.supports_copy_dst(),
            target.supports_render_attachment(),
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
