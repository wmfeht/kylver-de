// SPDX-License-Identifier: MIT

use super::*;
use crate::wgpu;

pub(super) struct PaddedBuffer {
    pub(super) id: ClientBufferId,
    width: u32,
    height: u32,
    stride: u32,
    pixels: Vec<u8>,
}

impl PaddedBuffer {
    pub(super) fn gradient() -> Self {
        // Odd dimensions + non-256-aligned padded stride (13 * 4 = 52 active bytes + 12 padding = 64).
        let width = 13_u32;
        let height = 7_u32;
        let stride = 64_u32;
        let mut pixels = vec![0xEE_u8; (stride * height) as usize];
        for y in 0..height {
            for x in 0..width {
                let off = (y * stride + x * 4) as usize;
                pixels[off] = (x * 15) as u8;
                pixels[off + 1] = (y * 30) as u8;
                pixels[off + 2] = 0x42;
                pixels[off + 3] = 0xFF;
            }
        }
        Self {
            id: ClientBufferId(10),
            width,
            height,
            stride,
            pixels,
        }
    }

    pub(super) fn upload(&self, ctx: &VulkanHostContext, cache: &mut ShmTextureCache) -> u64 {
        let buf_id = self.id;
        let Self {
            width,
            height,
            stride,
            ref pixels,
            ..
        } = *self;
        let gen_1 = {
            let entry = cache
                .upload_full(
                    ctx,
                    buf_id,
                    width,
                    height,
                    stride,
                    ShmPixelFormat::Abgr8888,
                    pixels,
                )
                .expect("full SHM upload");
            assert_eq!(entry.width(), width);
            assert_eq!(entry.height(), height);
            assert!(!entry.is_dmabuf());
            assert_eq!(entry.raw_image(), None);
            assert!(!entry.format().is_opaque);
            assert_eq!(entry.format().wgpu_format, wgpu::TextureFormat::Rgba8Unorm);

            let readback = readback_texture_bytes(ctx, entry.texture(), width, height);
            for y in 0..height {
                for x in 0..width {
                    let idx = ((y * width + x) * 4) as usize;
                    assert_eq!(
                        &readback[idx..idx + 4],
                        &[(x * 15) as u8, (y * 30) as u8, 0x42, 0xFF],
                        "pixel mismatch at ({x}, {y}) after full upload"
                    );
                }
            }
            entry.generation()
        };
        assert_eq!(cache.len(), 1);
        assert!(cache.contains(buf_id));
        gen_1
    }

    fn paint_damage(&mut self) {
        // Mutate both damaged rectangles and one pixel outside them.
        self.pixels[0..4].copy_from_slice(&[0x99, 0x99, 0x99, 0xFF]);
        self.paint(3..8, 2..5, [0x10, 0xA0, 0xF0, 0xFF]);
        self.paint(11..13, 5..7, [0xF0, 0x20, 0x30, 0xFF]);
    }

    fn paint(&mut self, columns: std::ops::Range<u32>, rows: std::ops::Range<u32>, color: [u8; 4]) {
        for y in rows {
            for x in columns.clone() {
                let off = (y * self.stride + x * 4) as usize;
                self.pixels[off..off + 4].copy_from_slice(&color);
            }
        }
    }

    pub(super) fn damage(
        &mut self,
        ctx: &VulkanHostContext,
        cache: &mut ShmTextureCache,
        gen_1: u64,
    ) {
        self.paint_damage();
        let Self {
            width,
            height,
            stride,
            ref pixels,
            ..
        } = *self;

        // Include an out-of-bounds rect, a zero-area rect, and an edge-clamped rect.
        let damage = [
            (3, 2, 5, 3),
            (100, 100, 10, 10),
            (1, 1, 0, 4),
            (11, 5, 20, 20),
        ];
        {
            let entry = cache
                .upload_damage(
                    ctx,
                    self.id,
                    width,
                    height,
                    stride,
                    ShmPixelFormat::Abgr8888,
                    pixels,
                    &damage,
                )
                .expect("partial damage upload");
            assert_eq!(
                entry.generation(),
                gen_1,
                "in-place damage upload must reuse texture without advancing generation"
            );
            let readback = readback_texture_bytes(ctx, entry.texture(), width, height);

            // Pixel (0, 0) was outside damage rects => must retain its original value.
            assert_eq!(&readback[0..4], &[0, 0, 0x42, 0xFF]);
            // Pixel (4, 3) was inside (3, 2, 5, 3) => must reflect updated value.
            let p1 = ((3 * width + 4) * 4) as usize;
            assert_eq!(&readback[p1..p1 + 4], &[0x10, 0xA0, 0xF0, 0xFF]);
            // Pixel (12, 6) was inside clamped (11, 5, 20, 20) => must reflect updated value.
            let p2 = ((6 * width + 12) * 4) as usize;
            assert_eq!(&readback[p2..p2 + 4], &[0xF0, 0x20, 0x30, 0xFF]);
        }
    }
}

pub(super) fn check_resize(
    ctx: &VulkanHostContext,
    cache: &mut ShmTextureCache,
    buf_id: ClientBufferId,
    gen_1: u64,
) {
    // Resizing via `upload_damage` with a tiny damage rect must recreate the texture and
    // perform a FULL upload so pixels outside the damage rect are initialized properly.
    let new_w = 5_u32;
    let new_h = 4_u32;
    let new_stride = new_w * 4;
    let mut resized_pixels = vec![0_u8; (new_stride * new_h) as usize];
    for chunk in resized_pixels.as_chunks_mut::<4>().0 {
        *chunk = [0x11, 0x22, 0x33, 0x44];
    }
    let gen_2 = {
        let entry = cache
            .upload_damage(
                ctx,
                buf_id,
                new_w,
                new_h,
                new_stride,
                ShmPixelFormat::Xrgb8888,
                &resized_pixels,
                &[(0, 0, 1, 1)],
            )
            .expect("resized damage upload");
        assert!(
            entry.generation() > gen_1,
            "resize/format change must advance generation"
        );
        assert!(entry.format().is_opaque);
        assert_eq!(entry.format().wgpu_format, wgpu::TextureFormat::Bgra8Unorm);

        let readback = readback_texture_bytes(ctx, entry.texture(), new_w, new_h);
        let last = (((new_h - 1) * new_w + (new_w - 1)) * 4) as usize;
        assert_eq!(
            &readback[last..last + 4],
            &[0x11, 0x22, 0x33, 0x44],
            "resized texture must receive a full upload even when damage is a 1x1 rect"
        );
        entry.generation()
    };
    assert!(gen_2 > gen_1);
}

pub(super) fn reject_oversized_shm(
    ctx: &VulkanHostContext,
    shm: &mut ShmTextureCache,
    buf_id: ClientBufferId,
    max_dim: u32,
) {
    // Dimensions exceeding `max_texture_dimension_2d` must return `InvalidDimensions`, never
    // panic inside `wgpu::Device::create_texture`.
    assert!(matches!(
        shm.upload_full(
            ctx,
            buf_id,
            max_dim + 1,
            1,
            (max_dim + 1).saturating_mul(4),
            ShmPixelFormat::Abgr8888,
            &[],
        ),
        Err(GpuError::InvalidDimensions { width, height: 1 }) if width == max_dim + 1
    ));
    assert!(matches!(
        shm.upload_full(
            ctx,
            buf_id,
            1,
            max_dim + 1,
            4,
            ShmPixelFormat::Abgr8888,
            &[],
        ),
        Err(GpuError::InvalidDimensions { width: 1, height }) if height == max_dim + 1
    ));
    assert!(matches!(
        shm.upload_full(
            ctx,
            buf_id,
            u32::MAX,
            1,
            u32::MAX,
            ShmPixelFormat::Abgr8888,
            &[],
        ),
        Err(GpuError::InvalidDimensions {
            width: u32::MAX,
            height: 1
        })
    ));
}

pub(super) fn reject_invalid_uploads(
    ctx: &VulkanHostContext,
    cache: &mut ShmTextureCache,
    buf_id: ClientBufferId,
) {
    // Validation errors on invalid dimensions / stride / buffer length.
    let zero_width = cache.upload_full(ctx, buf_id, 0, 4, 16, ShmPixelFormat::Abgr8888, &[]);
    assert!(matches!(
        zero_width,
        Err(GpuError::InvalidDimensions {
            width: 0,
            height: 4
        })
    ));
    let short_stride = cache.upload_full(ctx, buf_id, 4, 4, 12, ShmPixelFormat::Abgr8888, &[0; 64]);
    assert!(matches!(short_stride, Err(GpuError::DmabufImport(_))));
    let short_buffer = cache.upload_full(ctx, buf_id, 4, 4, 16, ShmPixelFormat::Abgr8888, &[0; 48]);
    assert!(matches!(short_buffer, Err(GpuError::DmabufImport(_))));
}

pub(super) fn check_eviction(
    ctx: &VulkanHostContext,
    cache: &mut ShmTextureCache,
    buf_id: ClientBufferId,
) {
    // Eviction, retain, and clear.
    let other_id = ClientBufferId(20);
    let _ = cache
        .upload_full(
            ctx,
            other_id,
            2,
            2,
            8,
            ShmPixelFormat::Argb8888,
            &[0xAA; 16],
        )
        .expect("upload second buffer");
    assert_eq!(cache.len(), 2);
    cache.retain(|id, _| id == other_id);
    assert_eq!(cache.len(), 1);
    assert!(cache.get(buf_id).is_none());
    let removed = cache.evict(other_id);
    assert!(removed);
    let removed_again = cache.evict(other_id);
    assert!(!removed_again);
    assert!(cache.is_empty());
}

pub(super) fn reject_huge_stride(
    ctx: &VulkanHostContext,
    shm: &mut ShmTextureCache,
    buf_id: ClientBufferId,
    max_dim: u32,
) {
    // Integer overflow / huge stride with valid dimensions must return `Err(DmabufImport)`
    // cleanly without panicking.
    let full = shm.upload_full(
        ctx,
        buf_id,
        1,
        max_dim,
        u32::MAX,
        ShmPixelFormat::Abgr8888,
        &[0; 16],
    );
    assert!(matches!(full, Err(GpuError::DmabufImport(_))));
    let damage = shm.upload_damage(
        ctx,
        buf_id,
        2,
        2,
        u32::MAX,
        ShmPixelFormat::Abgr8888,
        &[0; 16],
        &[(0, 0, u32::MAX, u32::MAX)],
    );
    assert!(matches!(damage, Err(GpuError::DmabufImport(_))));
}
