// SPDX-License-Identifier: MIT

//! Staging buffer allocation, cropped copies and mapped row conversion.
use super::{
    BYTES_PER_PIXEL, CaptureCropRect, CapturePixelFormat, CaptureReadbackResult, CopyMetadata,
    GpuError, MapOutcomeSlot, MappedCaptureFrame, StagingSlot, VulkanHostContext,
};
use std::sync::{Arc, Mutex};

impl StagingSlot {
    pub(super) fn finish_mapping_with<R>(
        &self,
        meta: CopyMetadata,
        outcome: &MapOutcomeSlot,
        on_ready: impl FnOnce(MappedCaptureFrame<'_>) -> R,
    ) -> Result<R, GpuError> {
        let map_result = outcome
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();

        match map_result {
            Some(Ok(())) => {}
            Some(Err(err)) => {
                return Err(GpuError::Poll(format!(
                    "async capture staging buffer map failed: {err}"
                )));
            }
            None => {
                return Err(GpuError::Poll(
                    "async capture staging buffer signaled ready without outcome".to_owned(),
                ));
            }
        }

        let buffer = self.buffer.as_ref().ok_or_else(|| {
            GpuError::Poll("capture staging buffer missing during unpack".to_owned())
        })?;
        let mapped = buffer
            .slice(0..meta.required_bytes)
            .get_mapped_range()
            .map_err(|err| {
                GpuError::Poll(format!("failed to access mapped capture range: {err}"))
            })?;
        let result = on_ready(MappedCaptureFrame {
            generation: meta.generation,
            width: meta.width,
            height: meta.height,
            padded_bytes_per_row: meta.padded_bytes_per_row,
            pixel_format: meta.pixel_format,
            data: &mapped,
        });
        drop(mapped);
        buffer.unmap();
        Ok(result)
    }
}

pub(super) fn unpack_mapped_frame(frame: MappedCaptureFrame<'_>) -> CaptureReadbackResult {
    let meta = CopyMetadata {
        generation: frame.generation,
        width: frame.width,
        height: frame.height,
        padded_bytes_per_row: frame.padded_bytes_per_row,
        required_bytes: frame.data.len() as u64,
        pixel_format: frame.pixel_format,
    };
    CaptureReadbackResult {
        width: frame.width,
        height: frame.height,
        rgba: unpack_rows(frame.data, meta),
        pixel_format: frame.pixel_format,
    }
}

pub(super) fn create_staging_buffer(
    ctx: &VulkanHostContext,
    size_bytes: u64,
    label: &'static str,
) -> wgpu::Buffer {
    ctx.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: size_bytes,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    })
}

pub(super) struct CroppedTexture<'a> {
    pub(super) src_texture: &'a wgpu::Texture,
    pub(super) crop: CaptureCropRect,
}

impl CroppedTexture<'_> {
    pub(super) fn encode_copy(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        dst_buffer: &wgpu::Buffer,
        padded_bytes_per_row: u32,
    ) {
        let crop = self.crop;
        encoder.copy_texture_to_buffer(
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
            wgpu::TexelCopyBufferInfo {
                buffer: dst_buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bytes_per_row),
                    rows_per_image: Some(crop.height),
                },
            },
            wgpu::Extent3d {
                width: crop.width,
                height: crop.height,
                depth_or_array_layers: 1,
            },
        );
    }

    pub(super) fn read_sync(
        &self,
        ctx: &VulkanHostContext,
        buffer: &wgpu::Buffer,
        meta: CopyMetadata,
    ) -> Result<CaptureReadbackResult, GpuError> {
        self.submit_and_wait_map(ctx, buffer, meta, "kylver-capture-readback-sync")?;
        let result = read_mapped_buffer(buffer, meta)?;
        buffer.unmap();
        Ok(result)
    }

    pub(super) fn read_f16_sync(
        &self,
        ctx: &VulkanHostContext,
        buffer: &wgpu::Buffer,
        meta: CopyMetadata,
    ) -> Result<super::CaptureReadbackF16Result, GpuError> {
        self.submit_and_wait_map(ctx, buffer, meta, "kylver-capture-readback-f16-sync")?;
        let result = read_mapped_buffer_f16(buffer, meta)?;
        buffer.unmap();
        Ok(result)
    }

    fn submit_and_wait_map(
        &self,
        ctx: &VulkanHostContext,
        buffer: &wgpu::Buffer,
        meta: CopyMetadata,
        label: &'static str,
    ) -> Result<(), GpuError> {
        let mut encoder = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) });
        self.encode_copy(&mut encoder, buffer, meta.padded_bytes_per_row);
        let submission = ctx.queue().submit(Some(encoder.finish()));

        let outcome: MapOutcomeSlot = Arc::new(Mutex::new(None));
        let outcome_cb = Arc::clone(&outcome);
        buffer
            .slice(0..meta.required_bytes)
            .map_async(wgpu::MapMode::Read, move |res| {
                let mut guard = outcome_cb
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *guard = Some(res);
            });

        ctx.device()
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })
            .map_err(|err| GpuError::Poll(format!("synchronous capture poll failed: {err}")))?;

        let map_result = outcome
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();

        match map_result {
            Some(Ok(())) => Ok(()),
            Some(Err(err)) => Err(GpuError::Poll(format!(
                "synchronous capture staging buffer map failed: {err}"
            ))),
            None => Err(GpuError::Poll(
                "synchronous capture staging buffer map callback did not fire".to_owned(),
            )),
        }
    }
}

pub(super) fn validate_source_texture(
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
    if !src_texture.usage().contains(wgpu::TextureUsages::COPY_SRC) {
        return Err(GpuError::SurfacePresent(
            "capture source texture is missing COPY_SRC usage".to_owned(),
        ));
    }
    Ok(())
}

fn read_mapped_buffer(
    buffer: &wgpu::Buffer,
    meta: CopyMetadata,
) -> Result<CaptureReadbackResult, GpuError> {
    let mapped = buffer
        .slice(0..meta.required_bytes)
        .get_mapped_range()
        .map_err(|err| GpuError::Poll(format!("failed to access mapped capture range: {err}")))?;
    let rgba = unpack_rows(&mapped, meta);
    drop(mapped);
    Ok(CaptureReadbackResult {
        width: meta.width,
        height: meta.height,
        rgba,
        pixel_format: meta.pixel_format,
    })
}

fn read_mapped_buffer_f16(
    buffer: &wgpu::Buffer,
    meta: CopyMetadata,
) -> Result<super::CaptureReadbackF16Result, GpuError> {
    let mapped = buffer
        .slice(0..meta.required_bytes)
        .get_mapped_range()
        .map_err(|err| {
            GpuError::Poll(format!("failed to access mapped f16 capture range: {err}"))
        })?;
    let row_bytes = (meta.width as usize) * 8;
    let padded_row = meta.padded_bytes_per_row as usize;
    let mut rgba_f16 = Vec::with_capacity((meta.width as usize) * (meta.height as usize) * 4);
    for row in 0..(meta.height as usize) {
        let src_start = row * padded_row;
        let src_row = &mapped[src_start..src_start + row_bytes];
        for pair in src_row.as_chunks::<2>().0 {
            rgba_f16.push(u16::from_le_bytes(*pair));
        }
    }
    drop(mapped);
    Ok(super::CaptureReadbackF16Result {
        width: meta.width,
        height: meta.height,
        rgba_f16,
    })
}

fn unpack_rows(mapped: &[u8], meta: CopyMetadata) -> Vec<u8> {
    let CopyMetadata {
        width,
        height,
        padded_bytes_per_row,
        pixel_format,
        ..
    } = meta;
    let row_bytes = (width as usize) * (BYTES_PER_PIXEL as usize);
    let padded_row = padded_bytes_per_row as usize;
    let mut rgba = vec![0_u8; row_bytes * (height as usize)];

    for row in 0..(height as usize) {
        let src_start = row * padded_row;
        let src_row = &mapped[src_start..src_start + row_bytes];
        let dst_start = row * row_bytes;
        let dst_row = &mut rgba[dst_start..dst_start + row_bytes];

        match pixel_format {
            CapturePixelFormat::Rgba8Opaque => {
                dst_row.copy_from_slice(src_row);
                for px in dst_row.as_chunks_mut::<4>().0 {
                    px[3] = u8::MAX;
                }
            }
            CapturePixelFormat::Bgra8ToRgba8Opaque => {
                for (src_px, dst_px) in src_row
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(dst_row.as_chunks_mut::<4>().0.iter_mut())
                {
                    dst_px[0] = src_px[2];
                    dst_px[1] = src_px[1];
                    dst_px[2] = src_px[0];
                    dst_px[3] = u8::MAX;
                }
            }
            // Verbatim 4-bpp copy: never overwrite byte 3, which holds the top 6 bits of Blue.
            CapturePixelFormat::Rgb10a2Raw => {
                dst_row.copy_from_slice(src_row);
            }
        }
    }

    rgba
}
