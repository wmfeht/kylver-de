// SPDX-License-Identifier: MIT

//! Synchronous offscreen RGBA readback with padded GPU rows.

use std::sync::mpsc;

use super::geometry::PhysicalSize;
use super::{SceneCompositor, SceneFrame, SceneResources};
use crate::{GpuError, VulkanHostContext};

impl SceneCompositor {
    /// Convenience offscreen helper that renders `frame` into a temporary `Rgba8Unorm` texture in
    /// **one** `CommandEncoder` / `queue.submit`, reads back tightly packed RGBA8 pixels, and
    /// returns them (`output_width * output_height * 4` bytes).
    ///
    /// Intended for headless `llvmpipe` pixel verification tests and deterministic software
    /// rendering checks.
    ///
    /// # Errors
    /// Returns [`GpuError::DeviceLost`], [`GpuError::InvalidDimensions`],
    /// [`GpuError::RendererInit`], or [`GpuError::Poll`].
    pub fn render_offscreen_rgba(
        &mut self,
        ctx: &VulkanHostContext,
        frame: &SceneFrame<'_>,
        resources: &mut SceneResources<'_>,
    ) -> Result<Vec<u8>, GpuError> {
        let size = frame.physical_size();
        size.validate(ctx)?;
        let target = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-scene-offscreen-target"),
            size: wgpu::Extent3d {
                width: frame.output_width,
                height: frame.output_height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-scene-offscreen-encoder"),
            });
        self.encode_scene_pass(
            ctx,
            &mut encoder,
            &view,
            wgpu::TextureFormat::Rgba8Unorm,
            frame,
            resources,
        )?;

        let copy = Readback::encode(ctx.device(), &mut encoder, &target, size);
        let submission = ctx.queue().submit([encoder.finish()]);
        drop(view);
        drop(target);

        copy.finish(ctx, submission)
    }
}

/// Reads back an `Rgba8Unorm` / `Bgra8Unorm` (4 bytes/pixel) `wgpu::Texture` created with
/// `COPY_SRC` into tightly packed bytes (`width * height * 4`).
///
/// # Errors
/// Returns [`GpuError::DeviceLost`], [`GpuError::InvalidDimensions`], or [`GpuError::Poll`].
pub fn readback_texture_rgba(
    ctx: &VulkanHostContext,
    texture: &wgpu::Texture,
    width: u32,
    height: u32,
) -> Result<Vec<u8>, GpuError> {
    let size = PhysicalSize { width, height };
    size.validate(ctx)?;
    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-scene-readback-encoder"),
        });

    let copy = Readback::encode(ctx.device(), &mut encoder, texture, size);
    let submission = ctx.queue().submit([encoder.finish()]);

    copy.finish(ctx, submission)
}

struct Readback {
    staging: wgpu::Buffer,
    padded_row: u32,
    size: PhysicalSize,
}

impl Readback {
    fn encode(
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        texture: &wgpu::Texture,
        size: PhysicalSize,
    ) -> Self {
        let PhysicalSize { width, height } = size;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let unpadded_row = width.saturating_mul(4);
        let padded_row = unpadded_row.div_ceil(align).saturating_mul(align);
        let buffer_size = u64::from(padded_row).saturating_mul(u64::from(height));

        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kylver-scene-readback-staging"),
            size: buffer_size.max(4),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );

        Self {
            staging,
            padded_row,
            size,
        }
    }

    fn finish(
        self,
        ctx: &VulkanHostContext,
        submission: wgpu::SubmissionIndex,
    ) -> Result<Vec<u8>, GpuError> {
        let Self {
            staging,
            padded_row,
            size: PhysicalSize { width, height },
        } = self;
        let slice = staging.slice(..);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        ctx.device()
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })
            .map_err(|err| GpuError::Poll(err.to_string()))?;

        let map_result = rx
            .recv()
            .map_err(|err| GpuError::Poll(format!("staging buffer map channel failed: {err}")))?;
        map_result.map_err(|err| GpuError::Poll(format!("staging buffer map failed: {err}")))?;

        let unpadded_row = (width as usize).saturating_mul(4);
        let padded_stride = padded_row as usize;
        let mapped = slice
            .get_mapped_range()
            .map_err(|err| GpuError::Poll(format!("staging buffer map range failed: {err}")))?;
        let mut out = Vec::with_capacity(unpadded_row.saturating_mul(height as usize));
        for row in 0..(height as usize) {
            let start = row.saturating_mul(padded_stride);
            out.extend_from_slice(&mapped[start..start + unpadded_row]);
        }
        drop(mapped);
        staging.unmap();
        Ok(out)
    }
}
