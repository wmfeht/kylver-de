// SPDX-License-Identifier: MIT

//! Readback ring fixtures and state assertions.
use super::super::{CaptureReadbackResult, CaptureSlotTicket};
use super::{AsyncCaptureReadback, CaptureCropRect, GpuError, VulkanHostContext};
use std::thread;
use std::time::{Duration, Instant};

/// Uploads a deterministic per-pixel pattern into a GPU texture with the requested `format`.
/// Each pixel `(x, y)` encodes `(r, g, b, a)` with deliberately non-opaque alpha `(x ^ y) & 0x7F`
/// so tests prove alpha is normalized to `255` and BGRA→RGBA channel swizzling is exact.
pub(super) fn upload_pattern_texture(
    ctx: &VulkanHostContext,
    (width, height): (u32, u32),
    format: wgpu::TextureFormat,
    frame_tag: u8,
) -> wgpu::Texture {
    let is_bgra = matches!(
        format,
        wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
    );

    let mut data = vec![0_u8; (width * height * 4) as usize];
    for y in 0..height {
        for x in 0..width {
            let r = ((x.wrapping_mul(3).wrapping_add(u32::from(frame_tag))) & 0xFF) as u8;
            let g = ((y.wrapping_mul(5).wrapping_add(17)) & 0xFF) as u8;
            let b = (((x.wrapping_add(y)).wrapping_mul(7)) & 0xFF) as u8;
            let a = ((x ^ y) & 0x7F) as u8; // deliberately semi-transparent / zero alpha!
            let idx = ((y * width + x) * 4) as usize;
            if is_bgra {
                data[idx] = b;
                data[idx + 1] = g;
                data[idx + 2] = r;
                data[idx + 3] = a;
            } else {
                data[idx] = r;
                data[idx + 1] = g;
                data[idx + 2] = b;
                data[idx + 3] = a;
            }
        }
    }

    let texture = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("kylver-test-capture-src"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });

    ctx.queue().write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &data,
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
    texture
}

pub(super) fn assert_matches_pattern(
    result: &CaptureReadbackResult,
    crop: CaptureCropRect,
    frame_tag: u8,
) {
    assert_eq!(result.width, crop.width);
    assert_eq!(result.height, crop.height);
    assert_eq!(
        result.rgba.len(),
        (crop.width * crop.height * 4) as usize,
        "captured RGBA buffer must be tightly packed"
    );
    for ly in 0..crop.height {
        for lx in 0..crop.width {
            let x = crop.x + lx;
            let y = crop.y + ly;
            let expected_r = ((x.wrapping_mul(3).wrapping_add(u32::from(frame_tag))) & 0xFF) as u8;
            let expected_g = ((y.wrapping_mul(5).wrapping_add(17)) & 0xFF) as u8;
            let expected_b = (((x.wrapping_add(y)).wrapping_mul(7)) & 0xFF) as u8;
            let idx = ((ly * crop.width + lx) * 4) as usize;
            let actual = &result.rgba[idx..idx + 4];
            assert_eq!(
                actual,
                [expected_r, expected_g, expected_b, 255],
                "pixel mismatch at crop local ({lx}, {ly}) / src ({x}, {y})"
            );
        }
    }
}

pub(super) fn poll_until_ready(
    readback: &mut AsyncCaptureReadback,
    ctx: &VulkanHostContext,
) -> CaptureReadbackResult {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(result) = readback
            .try_poll_ready(ctx)
            .expect("try_poll_ready must succeed")
        {
            return result;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for async capture readback to become ready"
        );
        thread::yield_now();
    }
}

pub(super) fn assert_invalid_crops(
    ctx: &VulkanHostContext,
    readback: &mut AsyncCaptureReadback,
    rgba_tex: &wgpu::Texture,
    src_size: (u32, u32),
) {
    // Invalid crops must return Err(GpuError::InvalidDimensions)
    assert!(matches!(
        readback.read_region_sync(
            ctx,
            rgba_tex,
            wgpu::TextureFormat::Rgba8Unorm,
            src_size,
            CaptureCropRect::new(0, 0, 0, 19),
        ),
        Err(GpuError::InvalidDimensions { width: 0, .. })
    ));
    assert!(matches!(
        readback.read_region_sync(
            ctx,
            rgba_tex,
            wgpu::TextureFormat::Rgba8Unorm,
            src_size,
            CaptureCropRect::new(80, 10, 33, 19),
        ),
        Err(GpuError::InvalidDimensions { .. })
    ));
}

pub(super) struct CaptureFrame<'a> {
    pub(super) ctx: &'a VulkanHostContext,
    pub(super) texture: &'a wgpu::Texture,
    pub(super) format: wgpu::TextureFormat,
    pub(super) size: (u32, u32),
    pub(super) crop: CaptureCropRect,
}

impl CaptureFrame<'_> {
    pub(super) fn encode(
        &self,
        readback: &mut AsyncCaptureReadback,
        label: &str,
    ) -> (wgpu::CommandEncoder, CaptureSlotTicket) {
        let mut encoder = self
            .ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) });
        let ticket = readback
            .encode_copy(
                self.ctx,
                &mut encoder,
                self.texture,
                self.format,
                self.size,
                self.crop,
            )
            .expect("encode capture frame");
        (encoder, ticket)
    }

    pub(super) fn submit_and_map(
        &self,
        readback: &mut AsyncCaptureReadback,
        label: &str,
    ) -> CaptureSlotTicket {
        let (encoder, ticket) = self.encode(readback, label);
        self.ctx.queue().submit(Some(encoder.finish()));
        readback.begin_map(ticket);
        ticket
    }
}

pub(super) fn assert_full_ring(readback: &AsyncCaptureReadback) {
    assert_eq!(readback.idle_slot_count(), 0);
    assert_eq!(readback.in_flight_count(), 2);
    assert_eq!(readback.buffer_allocation_count(), 2);
}

pub(super) fn assert_reset_ring(readback: &AsyncCaptureReadback) {
    assert_eq!(readback.idle_slot_count(), 2);
    assert_eq!(readback.in_flight_count(), 0);
    assert_eq!(readback.buffer_allocation_count(), 0);
}

pub(super) const DOUBLE_BUFFER_SIZE: (u32, u32) = (96, 64);
pub(super) fn assert_busy_copy_rejected(
    ctx: &VulkanHostContext,
    readback: &mut AsyncCaptureReadback,
    tex_a: &wgpu::Texture,
    crop: CaptureCropRect,
) {
    let src_size = DOUBLE_BUFFER_SIZE;
    // Third concurrent copy while both slots are busy must fail cleanly (no panic).
    let mut enc_busy = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-test-async-cap-busy"),
        });
    assert!(matches!(
        readback.encode_copy(
            ctx,
            &mut enc_busy,
            tex_a,
            wgpu::TextureFormat::Rgba8Unorm,
            src_size,
            crop,
        ),
        Err(GpuError::Poll(_))
    ));
}

pub(super) fn check_reused_frames(
    ctx: &VulkanHostContext,
    readback: &mut AsyncCaptureReadback,
    crop: CaptureCropRect,
) {
    let src_size = DOUBLE_BUFFER_SIZE;
    // Run two more back-to-back frames at the same dimensions: must reuse both pooled buffers
    // with ZERO additional buffer allocations!
    let tex_c = upload_pattern_texture(ctx, src_size, wgpu::TextureFormat::Rgba8Unorm, 33);
    let tex_d = upload_pattern_texture(ctx, src_size, wgpu::TextureFormat::Bgra8Unorm, 44);

    CaptureFrame {
        ctx,
        texture: &tex_c,
        format: wgpu::TextureFormat::Rgba8Unorm,
        size: src_size,
        crop,
    }
    .submit_and_map(readback, "kylver-test-async-cap-3");

    CaptureFrame {
        ctx,
        texture: &tex_d,
        format: wgpu::TextureFormat::Bgra8Unorm,
        size: src_size,
        crop,
    }
    .submit_and_map(readback, "kylver-test-async-cap-4");

    assert_eq!(
        readback.buffer_allocation_count(),
        2,
        "reusing pooled slots for identical crop sizes must perform zero extra buffer allocations"
    );

    let res_3 = poll_until_ready(readback, ctx);
    assert_matches_pattern(&res_3, crop, 33);
    let res_4 = poll_until_ready(readback, ctx);
    assert_matches_pattern(&res_4, crop, 44);
    assert_eq!(readback.idle_slot_count(), 2);
}

pub(super) fn texture_without_copy_src(
    ctx: &VulkanHostContext,
    src_size: (u32, u32),
) -> wgpu::Texture {
    ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("kylver-test-no-copy-src"),
        size: wgpu::Extent3d {
            width: src_size.0,
            height: src_size.1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

pub(super) fn assert_slot_evicted(readback: &AsyncCaptureReadback) {
    assert!(
        readback.slots[0].buffer.is_none(),
        "failed map/read must evict the pooled staging buffer"
    );
    assert_eq!(readback.slots[0].capacity_bytes, 0);
    assert_eq!(readback.idle_slot_count(), 1);
}

pub(super) fn assert_rejected_size(
    readback: &mut AsyncCaptureReadback,
    enc: &mut wgpu::CommandEncoder,
    frame: CaptureFrame<'_>,
) {
    let CaptureFrame {
        ctx,
        texture: valid_tex,
        format,
        size,
        crop,
    } = frame;
    // 1. Mismatched declared src_size vs actual texture dimensions
    assert!(matches!(
        readback.encode_copy(ctx, enc, valid_tex, format, size, crop,),
        Err(GpuError::InvalidDimensions {
            width: 32,
            height: 32
        })
    ));
    assert!(matches!(
        readback.read_region_sync(ctx, valid_tex, format, size, crop,),
        Err(GpuError::InvalidDimensions {
            width: 32,
            height: 32
        })
    ));
}

pub(super) fn inject_missing_outcome(readback: &mut AsyncCaptureReadback, crop: CaptureCropRect) {
    use super::CapturePixelFormat;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Mutex};

    // Inject a signaled-ready Mapping state whose outcome is `None` (map error path):
    // try_poll_ready must return Err(GpuError::Poll) AND evict slot 0's staging buffer so
    // no potentially poisoned/mapped buffer can ever be reused.
    readback.slots[0].state = super::super::SlotState::Mapping {
        meta: super::super::CopyMetadata {
            generation: 999,
            width: crop.width,
            height: crop.height,
            padded_bytes_per_row: 256,
            required_bytes: 256 * u64::from(crop.height),
            pixel_format: CapturePixelFormat::Rgba8Opaque,
        },
        ready: Arc::new(AtomicBool::new(true)),
        outcome: Arc::new(Mutex::new(None)),
    };
    readback.mapping_order.push_back(0);
}

pub(super) fn reset_midflight(ctx: &mut VulkanHostContext, readback: &mut AsyncCaptureReadback) {
    // Trigger GPU_LOST + reset while slot 0 is Mapping and slot 1 is Encoded.
    ctx.mark_lost();
    readback.reset_for_gpu_lost();
    assert_reset_ring(readback);
    assert!(readback.mapping_order.is_empty());

    // Recreate GPU context cleanly.
    ctx.recreate().expect("recreate VulkanHostContext");
    assert!(
        readback
            .try_poll_ready(ctx)
            .expect("poll after reset")
            .is_none()
    );
}

pub(super) fn check_fifo(
    readback: &mut AsyncCaptureReadback,
    ctx: &VulkanHostContext,
    crop: CaptureCropRect,
) {
    // Poll both frames in strict FIFO order.
    let res_1 = poll_until_ready(readback, ctx);
    assert_matches_pattern(&res_1, crop, 1);
    assert_eq!(readback.idle_slot_count(), 1);

    let res_2 = poll_until_ready(readback, ctx);
    assert_matches_pattern(&res_2, crop, 2);
    assert_eq!(readback.idle_slot_count(), 2);
    assert!(
        readback
            .try_poll_ready(ctx)
            .expect("poll when empty")
            .is_none()
    );
}

#[test]
fn try_poll_ready_with_exposes_mapped_rows_and_generation() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut readback = AsyncCaptureReadback::new();
    let crop = CaptureCropRect::new(0, 0, 12, 6);
    let src = upload_pattern_texture(&ctx, (16, 12), wgpu::TextureFormat::Bgra8Unorm, 7);
    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("test-mapped-view"),
        });
    let ticket = readback
        .encode_copy(
            &ctx,
            &mut encoder,
            &src,
            wgpu::TextureFormat::Bgra8Unorm,
            (16, 12),
            crop,
        )
        .expect("encode copy");
    let _ = ctx.queue().submit([encoder.finish()]);
    readback.begin_map(ticket);

    let deadline = Instant::now() + Duration::from_secs(5);
    let seen = loop {
        if let Some(info) = readback
            .try_poll_ready_with(&ctx, |frame| {
                let first_px = [frame.data[0], frame.data[1], frame.data[2], frame.data[3]];
                (
                    frame.generation,
                    frame.width,
                    frame.height,
                    frame.padded_bytes_per_row,
                    frame.pixel_format,
                    first_px,
                    frame.data.len(),
                )
            })
            .expect("try_poll_ready_with")
        {
            break info;
        }
        assert!(Instant::now() < deadline, "timed out waiting for async map");
        thread::sleep(Duration::from_millis(2));
    };

    assert_eq!(seen.0, ticket.generation());
    assert_eq!((seen.1, seen.2), (12, 6));
    assert_eq!(seen.3, wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    assert_eq!(seen.4, super::super::CapturePixelFormat::Bgra8ToRgba8Opaque);
    // (0, 0) with frame_tag=7 -> R=7, G=17, B=0, A=0 stored in BGRA order.
    assert_eq!(seen.5, [0, 17, 7, 0]);
    assert_eq!(seen.6, (wgpu::COPY_BYTES_PER_ROW_ALIGNMENT * 6) as usize);
    assert_eq!(readback.idle_slot_count(), 2);
}
