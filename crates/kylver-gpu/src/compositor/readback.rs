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

        let copy = Readback::encode(ctx.device(), &mut encoder, &target, size, 4);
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
    readback_texture_bytes(ctx, texture, width, height, 4)
}

/// Reads back an `Rgba16Float` (8 bytes/pixel) `wgpu::Texture` created with `COPY_SRC`, converting
/// each IEEE 754 binary16 channel via [`f16_to_f32`] into `[r, g, b, a]` `f32` pixels
/// (`width * height` entries).
///
/// # Errors
/// Returns [`GpuError::SurfacePresent`] if `texture.format()` is not
/// [`wgpu::TextureFormat::Rgba16Float`], or [`GpuError::DeviceLost`],
/// [`GpuError::InvalidDimensions`], or [`GpuError::Poll`].
pub fn readback_texture_rgba_f32(
    ctx: &VulkanHostContext,
    texture: &wgpu::Texture,
    width: u32,
    height: u32,
) -> Result<Vec<[f32; 4]>, GpuError> {
    if texture.format() != wgpu::TextureFormat::Rgba16Float {
        return Err(GpuError::SurfacePresent(format!(
            "readback_texture_rgba_f32 requires Rgba16Float, got {:?}",
            texture.format()
        )));
    }
    let raw = readback_texture_bytes(ctx, texture, width, height, 8)?;
    Ok(raw
        .as_chunks::<8>()
        .0
        .iter()
        .map(|px| {
            [
                f16_to_f32(u16::from_le_bytes([px[0], px[1]])),
                f16_to_f32(u16::from_le_bytes([px[2], px[3]])),
                f16_to_f32(u16::from_le_bytes([px[4], px[5]])),
                f16_to_f32(u16::from_le_bytes([px[6], px[7]])),
            ]
        })
        .collect())
}

/// Reads back an `Rgb10a2Unorm` (4 bytes/pixel) `wgpu::Texture` created with `COPY_SRC`, unpacking
/// each little-endian `A2B10G10R10` word via [`unpack_rgb10a2`] into integer `[r, g, b, a]` codes
/// (`r, g, b` in `0..=1023`, `a` in `0..=3`; `width * height` entries).
///
/// # Errors
/// Returns [`GpuError::SurfacePresent`] if `texture.format()` is not
/// [`wgpu::TextureFormat::Rgb10a2Unorm`], or [`GpuError::DeviceLost`],
/// [`GpuError::InvalidDimensions`], or [`GpuError::Poll`].
pub fn readback_texture_rgb10a2(
    ctx: &VulkanHostContext,
    texture: &wgpu::Texture,
    width: u32,
    height: u32,
) -> Result<Vec<[u16; 4]>, GpuError> {
    if texture.format() != wgpu::TextureFormat::Rgb10a2Unorm {
        return Err(GpuError::SurfacePresent(format!(
            "readback_texture_rgb10a2 requires Rgb10a2Unorm, got {:?}",
            texture.format()
        )));
    }
    let raw = readback_texture_bytes(ctx, texture, width, height, 4)?;
    Ok(raw
        .as_chunks::<4>()
        .0
        .iter()
        .map(|px| unpack_rgb10a2(u32::from_le_bytes(*px)))
        .collect())
}

/// Converts an IEEE 754 binary16 (`f16`) bit pattern to `f32` without loss, preserving signed
/// zero, subnormals, normals, infinities, and NaN payloads.
#[must_use]
pub fn f16_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exp = u32::from((bits >> 10) & 0x001f);
    let mant = u32::from(bits & 0x03ff);

    let out_bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let mut m = mant;
            let mut e: i32 = -14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03ff;
            let f32_exp = u32::try_from(e + 127).unwrap_or(0) << 23;
            sign | f32_exp | (m << 13)
        }
    } else if exp == 0x1f {
        sign | 0x7f80_0000 | (mant << 13)
    } else {
        // IEEE 754 exponent rebias: 127 (f32) - 15 (f16) = 112.
        sign | ((exp + 112) << 23) | (mant << 13)
    };
    f32::from_bits(out_bits)
}

/// Unpacks a little-endian `Rgb10a2Unorm` (`A2B10G10R10`) packed 32-bit texel into integer
/// `[r, g, b, a]` codes (`r, g, b` in `0..=1023`, `a` in `0..=3`).
#[must_use]
pub const fn unpack_rgb10a2(packed: u32) -> [u16; 4] {
    [
        (packed & 0x03ff) as u16,
        ((packed >> 10) & 0x03ff) as u16,
        ((packed >> 20) & 0x03ff) as u16,
        ((packed >> 30) & 0x0003) as u16,
    ]
}

fn readback_texture_bytes(
    ctx: &VulkanHostContext,
    texture: &wgpu::Texture,
    width: u32,
    height: u32,
    bytes_per_pixel: u32,
) -> Result<Vec<u8>, GpuError> {
    let size = PhysicalSize { width, height };
    size.validate(ctx)?;
    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-scene-readback-encoder"),
        });

    let copy = Readback::encode(ctx.device(), &mut encoder, texture, size, bytes_per_pixel);
    let submission = ctx.queue().submit([encoder.finish()]);

    copy.finish(ctx, submission)
}

struct Readback {
    staging: wgpu::Buffer,
    padded_row: u32,
    bytes_per_pixel: u32,
    size: PhysicalSize,
}

impl Readback {
    fn encode(
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        texture: &wgpu::Texture,
        size: PhysicalSize,
        bytes_per_pixel: u32,
    ) -> Self {
        let PhysicalSize { width, height } = size;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let unpadded_row = width.saturating_mul(bytes_per_pixel);
        let padded_row = unpadded_row.div_ceil(align).saturating_mul(align);
        let buffer_size = u64::from(padded_row).saturating_mul(u64::from(height));

        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kylver-scene-readback-staging"),
            size: buffer_size.max(u64::from(bytes_per_pixel)),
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
            bytes_per_pixel,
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
            bytes_per_pixel,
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

        let unpadded_row = (width as usize).saturating_mul(bytes_per_pixel as usize);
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

#[cfg(test)]
mod tests {
    use super::{f16_to_f32, readback_texture_rgb10a2, readback_texture_rgba_f32, unpack_rgb10a2};
    use crate::VulkanHostContext;

    fn pack_rgb10a2(r: u16, g: u16, b: u16, a: u16) -> u32 {
        u32::from(r & 0x03ff)
            | (u32::from(g & 0x03ff) << 10)
            | (u32::from(b & 0x03ff) << 20)
            | (u32::from(a & 0x0003) << 30)
    }

    #[test]
    fn f16_to_f32_preserves_exact_special_subnormal_and_hdr_values() {
        let cases = [
            (0x0000_u16, 0.0_f32),
            (0x8000_u16, -0.0_f32),
            (0x0001_u16, f32::from_bits(0x3380_0000)), // smallest subnormal: 2^-24
            (0x03ff_u16, 1023.0_f32 * f32::from_bits(0x3380_0000)), // largest subnormal
            (0x0400_u16, 2.0_f32.powi(-14)),           // smallest positive normal
            (0x3c00_u16, 1.0_f32),
            (0xbc00_u16, -1.0_f32),
            (0x5a58_u16, 203.0_f32),
            (0x70e2_u16, 10_000.0_f32),
            (0x7bff_u16, 65_504.0_f32),
            (0x7c00_u16, f32::INFINITY),
            (0xfc00_u16, f32::NEG_INFINITY),
        ];
        for (bits, expected) in cases {
            assert_eq!(
                f16_to_f32(bits).to_bits(),
                expected.to_bits(),
                "f16 bits {bits:#06x} converted to {}, expected {expected}",
                f16_to_f32(bits)
            );
        }

        // Quiet and signaling NaNs stay NaN and preserve payload bits.
        assert!(f16_to_f32(0x7e00).is_nan());
        assert_eq!(f16_to_f32(0x7e00).to_bits(), 0x7fc0_0000);
        assert!(f16_to_f32(0x7c01).is_nan());
        assert_eq!(f16_to_f32(0x7c01).to_bits(), 0x7f80_2000);
    }

    #[test]
    fn unpack_rgb10a2_extracts_exact_bit_fields() {
        assert_eq!(unpack_rgb10a2(0), [0, 0, 0, 0]);
        assert_eq!(
            unpack_rgb10a2(pack_rgb10a2(594, 1023, 0, 3)),
            [594, 1023, 0, 3]
        );
        assert_eq!(
            unpack_rgb10a2(pack_rgb10a2(1023, 594, 1, 2)),
            [1023, 594, 1, 2]
        );
        assert_eq!(unpack_rgb10a2(pack_rgb10a2(1, 2, 1023, 1)), [1, 2, 1023, 1]);
    }

    #[test]
    fn readback_texture_rgba_f32_roundtrips_padded_rows_bit_exact() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let (width, height) = (5_u32, 3_u32);
        let tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-test-readback-f16"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba16Float,
            usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });

        let sample_f16: [[u16; 4]; 5] = [
            [0x0000, 0x0001, 0x03ff, 0x3c00], // 0.0, min subnorm, max subnorm, 1.0
            [0x3c00, 0x5a58, 0x70e2, 0x3c00], // 1.0, 203.0, 10000.0, 1.0
            [0x0400, 0x8000, 0x7bff, 0x3800], // min norm, -0.0, 65504.0, 0.5
            [0x5a58, 0x0000, 0x3c00, 0x3c00],
            [0x70e2, 0x5a58, 0x0001, 0x0000],
        ];
        let mut upload = Vec::with_capacity((width * height * 8) as usize);
        let mut expected = Vec::with_capacity((width * height) as usize);
        for row in 0..height {
            for col in 0..width {
                let px = sample_f16[((row + col) as usize) % sample_f16.len()];
                for ch in px {
                    upload.extend_from_slice(&ch.to_le_bytes());
                }
                expected.push(px.map(f16_to_f32));
            }
        }
        ctx.queue().write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &upload,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 8),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );

        let actual =
            readback_texture_rgba_f32(&ctx, &tex, width, height).expect("readback Rgba16Float");
        assert_eq!(actual.len(), expected.len());
        for (idx, (got, want)) in actual.iter().zip(expected.iter()).enumerate() {
            assert_eq!(
                got.map(f32::to_bits),
                want.map(f32::to_bits),
                "pixel {idx} mismatch: got {got:?}, want {want:?}"
            );
        }
    }

    #[test]
    fn readback_texture_rgb10a2_roundtrips_padded_rows_bit_exact() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let (width, height) = (5_u32, 3_u32);
        let tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-test-readback-rgb10a2"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgb10a2Unorm,
            usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });

        let sample_codes: [[u16; 4]; 5] = [
            [0, 0, 0, 3],
            [594, 594, 594, 3],
            [1023, 1023, 1023, 3],
            [594, 1023, 1, 2],
            [1023, 0, 594, 1],
        ];
        let mut upload = Vec::with_capacity((width * height * 4) as usize);
        let mut expected = Vec::with_capacity((width * height) as usize);
        for row in 0..height {
            for col in 0..width {
                let px = sample_codes[((row + col) as usize) % sample_codes.len()];
                upload.extend_from_slice(&pack_rgb10a2(px[0], px[1], px[2], px[3]).to_le_bytes());
                expected.push(px);
            }
        }
        ctx.queue().write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &upload,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );

        let actual =
            readback_texture_rgb10a2(&ctx, &tex, width, height).expect("readback Rgb10a2Unorm");
        assert_eq!(actual, expected);
    }

    #[test]
    fn hdr_readback_helpers_reject_mismatched_texture_formats() {
        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let rgba8 = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-test-readback-mismatch"),
            size: wgpu::Extent3d {
                width: 2,
                height: 2,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });

        assert!(matches!(
            readback_texture_rgba_f32(&ctx, &rgba8, 2, 2),
            Err(crate::GpuError::SurfacePresent(_))
        ));
        assert!(matches!(
            readback_texture_rgb10a2(&ctx, &rgba8, 2, 2),
            Err(crate::GpuError::SurfacePresent(_))
        ));
    }
}
