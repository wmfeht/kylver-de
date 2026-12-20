// SPDX-License-Identifier: MIT

//! Pixel fixtures for direct, swizzled and sRGB blits.
use super::{CaptureCropRect, VulkanHostContext, aligned_bytes_per_row};

pub(super) fn destination(
    ctx: &VulkanHostContext,
    crop: CaptureCropRect,
    label: &str,
    format: wgpu::TextureFormat,
) -> wgpu::Texture {
    ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: crop.width,
            height: crop.height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    })
}

pub(super) fn rgba_pattern(
    ctx: &VulkanHostContext,
    (src_w, src_h): (u32, u32),
) -> (wgpu::Texture, Vec<u8>) {
    // Source texture in Rgba8Unorm with non-opaque alpha (a = 64) to prove alpha preservation
    // on DirectCopy and opaque forcing (a = 255) on XRGB8888 ShaderBlit.
    let src_tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("capture-blit-src-rgba8"),
        size: wgpu::Extent3d {
            width: src_w,
            height: src_h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });

    let mut src_bytes = vec![0_u8; (src_w * src_h * 4) as usize];
    for y in 0..src_h {
        for x in 0..src_w {
            let idx = ((y * src_w + x) * 4) as usize;
            src_bytes[idx] = ((x * 5 + 11) & 0xFF) as u8;
            src_bytes[idx + 1] = ((y * 7 + 19) & 0xFF) as u8;
            src_bytes[idx + 2] = (((x + y) * 3 + 31) & 0xFF) as u8;
            src_bytes[idx + 3] = 64;
        }
    }
    ctx.queue().write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &src_tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &src_bytes,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(src_w * 4),
            rows_per_image: Some(src_h),
        },
        wgpu::Extent3d {
            width: src_w,
            height: src_h,
            depth_or_array_layers: 1,
        },
    );
    (src_tex, src_bytes)
}

pub(super) fn srgb_ramps((src_w, src_h): (u32, u32)) -> (Vec<u8>, Vec<u8>) {
    // Build deterministic sRGB test ramp covering the full [0, 255] dynamic range including
    // the linear IEC 61966-2-1 toe (<= 10), midtones, and highlights, with non-opaque alpha.
    let mut rgba_srgb_bytes = vec![0_u8; (src_w * src_h * 4) as usize];
    let mut bgra_srgb_bytes = vec![0_u8; (src_w * src_h * 4) as usize];
    for y in 0..src_h {
        for x in 0..src_w {
            let idx = ((y * src_w + x) * 4) as usize;
            let r = ((x * 8 + (y & 7)) & 0xFF) as u8;
            let g = ((y * 16 + (x & 15)) & 0xFF) as u8;
            let b = (((x + y) * 11) & 0xFF) as u8;
            let a = 96_u8;
            rgba_srgb_bytes[idx] = r;
            rgba_srgb_bytes[idx + 1] = g;
            rgba_srgb_bytes[idx + 2] = b;
            rgba_srgb_bytes[idx + 3] = a;

            bgra_srgb_bytes[idx] = b;
            bgra_srgb_bytes[idx + 1] = g;
            bgra_srgb_bytes[idx + 2] = r;
            bgra_srgb_bytes[idx + 3] = a;
        }
    }
    (rgba_srgb_bytes, bgra_srgb_bytes)
}

pub(super) fn srgb_sources(
    ctx: &VulkanHostContext,
    (src_w, src_h): (u32, u32),
    bgra_srgb_bytes: &[u8],
    rgba_srgb_bytes: &[u8],
) -> (wgpu::Texture, wgpu::Texture) {
    let make_src = |label: &str, format: wgpu::TextureFormat, bytes: &[u8]| {
        let tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d {
                width: src_w,
                height: src_h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::COPY_DST
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        ctx.queue().write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(src_w * 4),
                rows_per_image: Some(src_h),
            },
            wgpu::Extent3d {
                width: src_w,
                height: src_h,
                depth_or_array_layers: 1,
            },
        );
        tex
    };

    let src_bgra_srgb = make_src(
        "capture-blit-src-bgra8-srgb",
        wgpu::TextureFormat::Bgra8UnormSrgb,
        bgra_srgb_bytes,
    );
    let src_rgba_srgb = make_src(
        "capture-blit-src-rgba8-srgb",
        wgpu::TextureFormat::Rgba8UnormSrgb,
        rgba_srgb_bytes,
    );
    (src_bgra_srgb, src_rgba_srgb)
}

pub(super) fn read_raw_texture_bytes(
    ctx: &VulkanHostContext,
    tex: &wgpu::Texture,
    crop: CaptureCropRect,
) -> Vec<u8> {
    let CaptureCropRect { width, height, .. } = crop;
    let padded_row = aligned_bytes_per_row(width).expect("aligned row");
    let total_bytes = u64::from(padded_row) * u64::from(height);
    let staging = ctx.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some("test-raw-readback"),
        size: total_bytes,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("test-raw-readback-enc"),
        });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: tex,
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
    let sub = ctx.queue().submit([encoder.finish()]);
    let slice = staging.slice(..);
    slice.map_async(wgpu::MapMode::Read, |res| {
        res.expect("map raw staging buffer");
    });
    ctx.device()
        .poll(wgpu::PollType::Wait {
            submission_index: Some(sub),
            timeout: None,
        })
        .expect("poll raw staging");
    let mapped = slice.get_mapped_range().expect("get mapped range");
    let row_bytes = (width * 4) as usize;
    let mut out = vec![0_u8; row_bytes * (height as usize)];
    for y in 0..(height as usize) {
        let src_start = y * (padded_row as usize);
        let dst_start = y * row_bytes;
        out[dst_start..dst_start + row_bytes]
            .copy_from_slice(&mapped[src_start..src_start + row_bytes]);
    }
    drop(mapped);
    staging.unmap();
    out
}

pub(super) struct CropPixels {
    pub(super) crop: CaptureCropRect,
    pub(super) src_w: u32,
}

impl CropPixels {
    pub(super) fn compare<'a>(&'a self, source: &'a [u8], output: &'a [u8]) -> PixelComparison<'a> {
        PixelComparison {
            region: self,
            source,
            output,
        }
    }
}

pub(super) struct PixelComparison<'a> {
    region: &'a CropPixels,
    source: &'a [u8],
    output: &'a [u8],
}

impl PixelComparison<'_> {
    fn for_each(&self, mut check: impl FnMut(u32, u32, usize, usize)) {
        let CropPixels { crop, src_w } = *self.region;
        for dy in 0..crop.height {
            for dx in 0..crop.width {
                let sx = crop.x + dx;
                let sy = crop.y + dy;
                let s_idx = ((sy * src_w + sx) * 4) as usize;
                let d_idx = ((dy * crop.width + dx) * 4) as usize;
                check(dx, dy, s_idx, d_idx);
            }
        }
    }

    pub(super) fn assert_direct_copy(&self) {
        let (src_bytes, direct_raw) = (self.source, self.output);
        self.for_each(|dx, dy, s_idx, d_idx| {
            assert_eq!(
                &direct_raw[d_idx..d_idx + 4],
                &src_bytes[s_idx..s_idx + 4],
                "DirectCopy pixel mismatch at ({dx}, {dy})"
            );
        });
    }

    pub(super) fn assert_opaque_swizzle(&self) {
        let (src_bytes, xrgb_raw) = (self.source, self.output);
        self.for_each(|dx, dy, s_idx, d_idx| {
            // Bgra8Unorm stores little-endian [B, G, R, A] with A forced to 255.
            assert_eq!(
                &xrgb_raw[d_idx..d_idx + 4],
                &[
                    src_bytes[s_idx + 2],
                    src_bytes[s_idx + 1],
                    src_bytes[s_idx],
                    255,
                ],
                "ShaderBlit XRGB8888 pixel mismatch at ({dx}, {dy})"
            );
        });
    }

    pub(super) fn assert_opaque_srgb(&self) {
        let (bgra_srgb_bytes, out_bgra) = (self.source, self.output);
        self.for_each(|dx, dy, s_idx, d_idx| {
            for ch in 0..3 {
                let expected = bgra_srgb_bytes[s_idx + ch];
                let actual = out_bgra[d_idx + ch];
                assert!(
                    actual.abs_diff(expected) <= 1,
                    "Bgra8UnormSrgb -> XRGB8888 channel {ch} mismatch at ({dx}, {dy}): got {actual}, expected {expected}"
                );
            }
            assert_eq!(
                out_bgra[d_idx + 3],
                255,
                "XRGB8888 alpha must be forced opaque at ({dx}, {dy})"
            );
        });
    }

    pub(super) fn assert_preserved_srgb(&self) {
        let (rgba_srgb_bytes, out_rgba) = (self.source, self.output);
        self.for_each(|dx, dy, s_idx, d_idx| {
            // Output is Bgra8Unorm ([B, G, R, A]); input is Rgba8UnormSrgb ([R, G, B, A]).
            let expected_bgra = [
                rgba_srgb_bytes[s_idx + 2],
                rgba_srgb_bytes[s_idx + 1],
                rgba_srgb_bytes[s_idx],
            ];
            for ch in 0..3 {
                let expected = expected_bgra[ch];
                let actual = out_rgba[d_idx + ch];
                assert!(
                    actual.abs_diff(expected) <= 1,
                    "Rgba8UnormSrgb -> ARGB8888 channel {ch} mismatch at ({dx}, {dy}): got {actual}, expected {expected}"
                );
            }
            assert_eq!(
                out_rgba[d_idx + 3],
                96,
                "ARGB8888 alpha must be preserved at ({dx}, {dy})"
            );
        });
    }

    pub(super) fn assert_preserved_alpha(&self) {
        let (src_bytes, argb_raw) = (self.source, self.output);
        let CropPixels { crop, src_w } = *self.region;
        assert_eq!(
            &argb_raw[0..4],
            &[
                src_bytes[((crop.y * src_w + crop.x) * 4) as usize + 2],
                src_bytes[((crop.y * src_w + crop.x) * 4) as usize + 1],
                src_bytes[((crop.y * src_w + crop.x) * 4) as usize],
                64,
            ]
        );
    }
}
