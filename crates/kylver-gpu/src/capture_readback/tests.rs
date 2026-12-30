// SPDX-License-Identifier: MIT

use crate::wgpu;
mod async_dmabuf;
mod blits;
mod dmabuf;
mod hdr;
mod pixels;
mod planar;
mod ring;

use super::{
    AsyncCaptureReadback, CaptureCropRect, CapturePixelFormat, DEFAULT_CAPTURE_SLOT_COUNT,
    aligned_bytes_per_row,
};
use crate::client_import::DmabufPlaneDesc;
use crate::device::VulkanHostContext;
use crate::dmabuf_bridge::{DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR};
use crate::error::GpuError;
use crate::scanout_target::ScanoutDmabufDesc;
use ring::{
    CaptureFrame, DOUBLE_BUFFER_SIZE, assert_busy_copy_rejected, assert_full_ring,
    assert_invalid_crops, assert_matches_pattern, assert_reset_ring, assert_slot_evicted,
    check_reused_frames, poll_until_ready, texture_without_copy_src, upload_pattern_texture,
};

fn capture_context() -> VulkanHostContext {
    VulkanHostContext::new().expect("init VulkanHostContext")
}

#[test]
fn aligned_bytes_per_row_handles_exact_unaligned_zero_and_overflow() {
    for (width, pitch) in [(1, 256), (33, 256), (64, 256), (65, 512), (333, 1536)] {
        assert_eq!(
            aligned_bytes_per_row(width).expect("valid width"),
            pitch,
            "{width}px"
        );
    }

    assert!(matches!(
        aligned_bytes_per_row(0),
        Err(GpuError::InvalidDimensions { width: 0, .. })
    ));
    assert!(matches!(
        aligned_bytes_per_row(u32::MAX),
        Err(GpuError::InvalidDimensions { .. })
    ));
    assert!(matches!(
        aligned_bytes_per_row((u32::MAX / 4) - 1),
        Err(GpuError::InvalidDimensions { .. })
    ));
}

#[test]
fn crop_validation_rejects_zero_and_out_of_bounds_cleanly() {
    assert!(
        CaptureCropRect::new(0, 0, 96, 64)
            .validate((96, 64))
            .is_ok()
    );
    assert!(
        CaptureCropRect::new(11, 7, 33, 19)
            .validate((96, 64))
            .is_ok()
    );

    let invalid_cases = [
        (CaptureCropRect::new(0, 0, 0, 10), (96, 64)),
        (CaptureCropRect::new(0, 0, 10, 0), (96, 64)),
        (CaptureCropRect::new(0, 0, 10, 10), (0, 64)),
        (CaptureCropRect::new(0, 0, 10, 10), (96, 0)),
        (CaptureCropRect::new(64, 0, 33, 19), (96, 64)), // 64 + 33 = 97 > 96
        (CaptureCropRect::new(0, 46, 33, 19), (96, 64)), // 46 + 19 = 65 > 64
        (CaptureCropRect::new(u32::MAX, 0, 2, 2), (96, 64)), // overflow
        (CaptureCropRect::new(0, u32::MAX, 2, 2), (96, 64)), // overflow
    ];

    for (crop, src_size) in invalid_cases {
        assert!(
            matches!(
                crop.validate(src_size),
                Err(GpuError::InvalidDimensions { .. })
            ),
            "expected InvalidDimensions for crop={crop:?}, src_size={src_size:?}"
        );
    }
}

#[test]
fn pixel_format_maps_rgba8_and_bgra8_and_rejects_unsupported() {
    use wgpu::TextureFormat::{Bgra8Unorm, Bgra8UnormSrgb, Rgba8Unorm, Rgba8UnormSrgb};
    for (format, expected) in [
        (Rgba8Unorm, CapturePixelFormat::Rgba8Opaque),
        (Rgba8UnormSrgb, CapturePixelFormat::Rgba8Opaque),
        (Bgra8Unorm, CapturePixelFormat::Bgra8ToRgba8Opaque),
        (Bgra8UnormSrgb, CapturePixelFormat::Bgra8ToRgba8Opaque),
    ] {
        assert_eq!(
            CapturePixelFormat::from_wgpu_format(format).expect("supported format"),
            expected,
            "{format:?}"
        );
    }
    assert!(matches!(
        CapturePixelFormat::from_wgpu_format(wgpu::TextureFormat::Rgba16Float),
        Err(GpuError::SurfacePresent(_))
    ));
}

#[test]
fn sync_readback_unaligned_crop_rgba8_and_bgra8_forces_opaque_alpha() {
    let ctx = capture_context();
    let mut readback = AsyncCaptureReadback::new();
    assert_eq!(readback.slot_count(), DEFAULT_CAPTURE_SLOT_COUNT);
    assert_eq!(readback.buffer_allocation_count(), 0);

    let src_size = (96_u32, 64_u32);
    let crop = CaptureCropRect::new(13, 11, 33, 19); // 33 * 4 = 132 (unaligned!)

    let mut check_pattern = |size, crop, format, tag| {
        let texture = upload_pattern_texture(&ctx, size, format, tag);
        let result = readback
            .read_region_sync(&ctx, &texture, format, size, crop)
            .expect("sync readback");
        assert_matches_pattern(&result, crop, tag);
        texture
    };
    let rgba_tex = check_pattern(src_size, crop, wgpu::TextureFormat::Rgba8Unorm, 5);
    // Bgra8Unorm must swap B<->R and force alpha = 255.
    let _bgra_tex = check_pattern(src_size, crop, wgpu::TextureFormat::Bgra8Unorm, 19);
    // 333 * 4 = 1332 bytes padded to 1536.
    let _large_tex = check_pattern(
        (400, 256),
        CaptureCropRect::new(29, 17, 333, 211),
        wgpu::TextureFormat::Bgra8Unorm,
        42,
    );

    assert_invalid_crops(&ctx, &mut readback, &rgba_tex, src_size);
}

#[test]
fn async_double_buffered_readback_reuses_slots_without_extra_allocations() {
    let ctx = capture_context();
    let mut readback = AsyncCaptureReadback::with_slot_count(2);
    assert_eq!(readback.idle_slot_count(), 2);
    assert_eq!(readback.buffer_allocation_count(), 0);

    let src_size = DOUBLE_BUFFER_SIZE;
    let crop = CaptureCropRect::new(7, 5, 33, 19);

    let tex_a = upload_pattern_texture(&ctx, src_size, wgpu::TextureFormat::Rgba8Unorm, 1);
    let tex_b = upload_pattern_texture(&ctx, src_size, wgpu::TextureFormat::Bgra8Unorm, 2);

    // Submit 2 back-to-back async copies filling both double-buffered slots.
    let ticket_1 = CaptureFrame {
        ctx: &ctx,
        texture: &tex_a,
        format: wgpu::TextureFormat::Rgba8Unorm,
        size: src_size,
        crop,
    }
    .submit_and_map(&mut readback, "kylver-test-async-cap-1");

    let ticket_2 = CaptureFrame {
        ctx: &ctx,
        texture: &tex_b,
        format: wgpu::TextureFormat::Bgra8Unorm,
        size: src_size,
        crop,
    }
    .submit_and_map(&mut readback, "kylver-test-async-cap-2");

    assert_ne!(ticket_1.slot_index(), ticket_2.slot_index());
    assert_full_ring(&readback);

    assert_busy_copy_rejected(&ctx, &mut readback, &tex_a, crop);

    ring::check_fifo(&mut readback, &ctx, crop);

    check_reused_frames(&ctx, &mut readback, crop);

    // Simulate GPU_LOST + reset_for_gpu_lost
    ctx.mark_lost();
    assert!(matches!(
        readback.read_region_sync(
            &ctx,
            &tex_a,
            wgpu::TextureFormat::Rgba8Unorm,
            src_size,
            crop,
        ),
        Err(GpuError::DeviceLost)
    ));
    readback.reset_for_gpu_lost();
    assert_reset_ring(&readback);
}

#[test]
fn sync_readback_succeeds_while_async_pool_is_busy_and_grows_only_when_larger() {
    let ctx = capture_context();
    let mut readback = AsyncCaptureReadback::with_slot_count(1);

    let src_size = (128_u32, 96_u32);
    let small_crop = CaptureCropRect::new(4, 4, 24, 16);
    let large_crop = CaptureCropRect::new(8, 8, 80, 48);

    let tex = upload_pattern_texture(&ctx, src_size, wgpu::TextureFormat::Rgba8Unorm, 7);

    // Occupy the single pooled slot with an async readback.
    CaptureFrame {
        ctx: &ctx,
        texture: &tex,
        format: wgpu::TextureFormat::Rgba8Unorm,
        size: src_size,
        crop: small_crop,
    }
    .submit_and_map(&mut readback, "kylver-test-async-occupy");
    assert_eq!(readback.idle_slot_count(), 0);
    assert_eq!(readback.buffer_allocation_count(), 1);

    let check_sync = |readback: &mut AsyncCaptureReadback, crop, message: &str| {
        let result = readback
            .read_region_sync(&ctx, &tex, wgpu::TextureFormat::Rgba8Unorm, src_size, crop)
            .expect(message);
        assert_matches_pattern(&result, crop, 7);
    };
    // A synchronous screenshot while all async slots are busy must still succeed via an
    // ephemeral staging buffer without clobbering the in-flight async capture!
    check_sync(
        &mut readback,
        large_crop,
        "sync readback while async slot is busy",
    );

    let async_res = poll_until_ready(&mut readback, &ctx);
    assert_matches_pattern(&async_res, small_crop, 7);
    assert_eq!(readback.idle_slot_count(), 1);

    // Growing the pooled slot for a larger crop reallocates once; shrinking back to a smaller
    // crop reuses the larger buffer with zero reallocation.
    check_sync(
        &mut readback,
        large_crop,
        "sync readback growing pooled slot",
    );
    assert_eq!(readback.buffer_allocation_count(), 2);

    check_sync(
        &mut readback,
        small_crop,
        "sync readback reusing larger pooled slot",
    );
    assert_eq!(
        readback.buffer_allocation_count(),
        2,
        "shrinking crop must reuse existing larger staging buffer without reallocating"
    );
}

#[test]
fn validates_source_texture_size_format_and_copy_src_usage() {
    let ctx = capture_context();
    let mut readback = AsyncCaptureReadback::new();

    let src_size = (64_u32, 48_u32);
    let crop = CaptureCropRect::new(4, 4, 16, 16);
    let valid_tex = upload_pattern_texture(&ctx, src_size, wgpu::TextureFormat::Rgba8Unorm, 3);
    let no_copy_src_tex = texture_without_copy_src(&ctx, src_size);

    let mut enc = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-test-validate-src"),
        });

    ring::assert_rejected_size(
        &mut readback,
        &mut enc,
        CaptureFrame {
            ctx: &ctx,
            texture: &valid_tex,
            format: wgpu::TextureFormat::Rgba8Unorm,
            size: (32, 32),
            crop,
        },
    );

    // Reject both mismatched format and missing COPY_SRC, in both APIs.
    for (texture, format) in [
        (&valid_tex, wgpu::TextureFormat::Bgra8Unorm),
        (&no_copy_src_tex, wgpu::TextureFormat::Rgba8Unorm),
    ] {
        assert!(matches!(
            readback.encode_copy(&ctx, &mut enc, texture, format, src_size, crop),
            Err(GpuError::SurfacePresent(_))
        ));
        assert!(matches!(
            readback.read_region_sync(&ctx, texture, format, src_size, crop),
            Err(GpuError::SurfacePresent(_))
        ));
    }
    assert_eq!(
        readback.buffer_allocation_count(),
        0,
        "rejected textures must not allocate any staging buffers"
    );
}

#[test]
fn stale_duplicate_out_of_range_tickets_and_mid_flight_gpu_lost_reset_are_safe() {
    let mut ctx = capture_context();
    let mut readback = AsyncCaptureReadback::with_slot_count(2);

    let src_size = (64_u32, 48_u32);
    let crop = CaptureCropRect::new(2, 2, 20, 14);
    let tex_1 = upload_pattern_texture(&ctx, src_size, wgpu::TextureFormat::Rgba8Unorm, 11);

    // Out-of-range ticket must be ignored safely.
    readback.begin_map(super::CaptureSlotTicket {
        slot_index: 99,
        generation: 1,
    });
    assert_eq!(readback.idle_slot_count(), 2);

    // Encode slot 0 -> Mapping, encode slot 1 -> leave in Encoded (mid-flight mix!).
    let frame = CaptureFrame {
        ctx: &ctx,
        texture: &tex_1,
        format: wgpu::TextureFormat::Rgba8Unorm,
        size: src_size,
        crop,
    };
    let ticket_0_pre_reset = frame.submit_and_map(&mut readback, "kylver-test-midflight-0");

    // Duplicate begin_map on an already-Mapping slot must be a no-op (no duplicate queue entry).
    readback.begin_map(ticket_0_pre_reset);
    assert_eq!(readback.mapping_order.len(), 1);

    let (enc_1, ticket_1_pre_reset) = frame.encode(&mut readback, "kylver-test-midflight-1");
    drop(enc_1); // intentionally unsubmitted Encoded slot when GPU_LOST hits

    assert_full_ring(&readback);

    ring::reset_midflight(&mut ctx, &mut readback);

    // Re-encode slot 0 on the recreated context; passing pre-reset ticket_0 (same slot_index 0,
    // older generation) or ticket_1 must NOT map or disturb the newly encoded slot 0!
    let tex_2 = upload_pattern_texture(&ctx, src_size, wgpu::TextureFormat::Rgba8Unorm, 77);
    let (enc_post, ticket_post) = CaptureFrame {
        ctx: &ctx,
        texture: &tex_2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        size: src_size,
        crop,
    }
    .encode(&mut readback, "kylver-test-post-reset");
    assert_eq!(ticket_post.slot_index(), ticket_0_pre_reset.slot_index());
    assert_ne!(ticket_post.generation(), ticket_0_pre_reset.generation());

    // Stale tickets ignored before submitting & mapping the real post-reset ticket.
    readback.begin_map(ticket_0_pre_reset);
    readback.begin_map(ticket_1_pre_reset);
    assert!(
        readback.mapping_order.is_empty(),
        "stale pre-reset tickets must be rejected even after same-slot re-encoding"
    );

    ctx.queue().submit(Some(enc_post.finish()));
    readback.begin_map(ticket_post);
    let res = poll_until_ready(&mut readback, &ctx);
    assert_matches_pattern(&res, crop, 77);
    assert_eq!(readback.buffer_allocation_count(), 1);
}

#[test]
fn poisoned_pooled_slot_buffer_is_evicted_on_map_failure() {
    let ctx = capture_context();
    let mut readback = AsyncCaptureReadback::with_slot_count(1);

    let src_size = (64_u32, 48_u32);
    let crop = CaptureCropRect::new(0, 0, 16, 16);
    let tex = upload_pattern_texture(&ctx, src_size, wgpu::TextureFormat::Rgba8Unorm, 9);

    // Prime slot 0 so it holds a real pooled staging buffer.
    let initial = readback
        .read_region_sync(&ctx, &tex, wgpu::TextureFormat::Rgba8Unorm, src_size, crop)
        .expect("initial sync capture");
    assert_matches_pattern(&initial, crop, 9);
    assert_eq!(readback.buffer_allocation_count(), 1);
    assert!(readback.slots[0].buffer.is_some());

    ring::inject_missing_outcome(&mut readback, crop);

    assert!(matches!(
        readback.try_poll_ready(&ctx),
        Err(GpuError::Poll(_))
    ));
    assert_slot_evicted(&readback);

    // Next capture allocates a fresh buffer cleanly and succeeds.
    let recovered = readback
        .read_region_sync(&ctx, &tex, wgpu::TextureFormat::Rgba8Unorm, src_size, crop)
        .expect("capture after slot eviction must allocate fresh buffer and succeed");
    assert_matches_pattern(&recovered, crop, 9);
    assert_eq!(readback.buffer_allocation_count(), 2);
}

#[test]
fn capture_dmabuf_formats_filters_renderable_8bit_prioritizes_linear_and_empty_when_unsupported() {
    use crate::format_table::{DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888};
    let tiled = 0x0100_0000_0000_0001_u64;
    let probed = dmabuf::probed_modifiers(tiled);

    // Software Vulkan / unsupported export strictly returns empty.
    assert!(super::capture_dmabuf_formats_from_modifiers(&probed, false).is_empty());

    let formats = super::capture_dmabuf_formats_from_modifiers(&probed, true);
    assert_eq!(
        formats,
        vec![
            super::CaptureDmabufFormat {
                fourcc: DRM_FORMAT_ARGB8888,
                modifiers: vec![DRM_FORMAT_MOD_LINEAR, tiled],
            },
            super::CaptureDmabufFormat {
                fourcc: DRM_FORMAT_XRGB8888,
                modifiers: vec![DRM_FORMAT_MOD_LINEAR],
            },
            super::CaptureDmabufFormat {
                fourcc: DRM_FORMAT_XBGR8888,
                modifiers: vec![tiled],
            },
        ]
    );
}

fn linear_argb<'a>(
    width: u32,
    height: u32,
    planes: &'a [DmabufPlaneDesc<'a>],
) -> ScanoutDmabufDesc<'a> {
    ScanoutDmabufDesc {
        width,
        height,
        fourcc: DRM_FORMAT_ARGB8888,
        modifier: DRM_FORMAT_MOD_LINEAR,
        planes,
    }
}

#[test]
fn validate_capture_dmabuf_desc_checks_dimensions_fourcc_planes_and_stride() {
    use std::os::fd::AsFd;

    use crate::dmabuf_bridge::DRM_FORMAT_ABGR8888;
    use crate::format_table::{DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888};
    let dummy_file = std::fs::File::open("/dev/null").expect("open /dev/null");
    let valid_plane = [DmabufPlaneDesc {
        fd: dummy_file.as_fd(),
        offset: 0,
        stride: 64 * 4,
    }];
    let crop = CaptureCropRect::new(4, 6, 64, 48);
    let valid = linear_argb(64, 48, &valid_plane);
    for fourcc in [
        DRM_FORMAT_ARGB8888,
        DRM_FORMAT_XRGB8888,
        DRM_FORMAT_ABGR8888,
        DRM_FORMAT_XBGR8888,
    ] {
        let desc = ScanoutDmabufDesc { fourcc, ..valid };
        let info = super::validate_capture_dmabuf_desc(&desc, crop, 4096)
            .expect("valid 8-bit capture descriptor must pass");
        assert_eq!(info.fourcc, fourcc);
    }

    dmabuf::assert_invalid_descriptors(&valid, crop);
    dmabuf::assert_capture_strides(&dummy_file, crop, &valid);
}

#[test]
fn validate_capture_modifier_props_and_foreign_queue_barriers() {
    use crate::dmabuf_bridge::{capture_dst_acquire_barrier, capture_dst_release_barrier};
    use ash::vk::{self, Handle};
    dmabuf::assert_modifier_support();

    let fake_img = vk::Image::from_raw(42);
    dmabuf::assert_copy_barriers(fake_img);

    let acq_att = capture_dst_acquire_barrier(fake_img, 1, false);
    assert_eq!(
        acq_att.new_layout,
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    );
    let rel_att = capture_dst_release_barrier(fake_img, 1, false);
    assert_eq!(
        rel_att.old_layout,
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    );
    assert_eq!(rel_att.new_layout, vk::ImageLayout::GENERAL);
}

#[test]
fn select_capture_blit_plan_matrix_chooses_direct_copy_or_shader_blit() {
    use crate::dmabuf_bridge::DRM_FORMAT_ABGR8888;
    use crate::format_table::{DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888, fourcc_to_client_format};

    let argb = fourcc_to_client_format(DRM_FORMAT_ARGB8888).expect("AR24");
    let xrgb = fourcc_to_client_format(DRM_FORMAT_XRGB8888).expect("XR24");
    let abgr = fourcc_to_client_format(DRM_FORMAT_ABGR8888).expect("AB24");
    let xbgr = fourcc_to_client_format(DRM_FORMAT_XBGR8888).expect("XB24");
    let both_src = wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::TEXTURE_BINDING;
    let plan = |src, dst| super::select_capture_blit_plan(src, both_src, dst, true, true);
    // Exact format match + non-opaque => DirectCopy.
    let direct = super::CaptureBlitPlan {
        strategy: super::CaptureBlitStrategy::DirectCopy,
        swap_rb: false,
        force_opaque: false,
        encode_srgb: false,
        color_transform: super::CaptureColorTransform::PassThrough,
    };
    assert_eq!(
        plan(wgpu::TextureFormat::Bgra8Unorm, argb).expect("Bgra8 -> AR24"),
        direct
    );
    assert_eq!(
        plan(wgpu::TextureFormat::Rgba8Unorm, abgr).expect("Rgba8 -> AB24"),
        direct
    );

    // Opaque target forces ShaderBlit with force_opaque = true even when wgpu format matches.
    let xrgb_plan = plan(wgpu::TextureFormat::Bgra8Unorm, xrgb).expect("Bgra8 -> XR24");
    assert_eq!(xrgb_plan.strategy, super::CaptureBlitStrategy::ShaderBlit);
    assert!(xrgb_plan.force_opaque);
    assert!(!xrgb_plan.encode_srgb);

    // Cross-format Rgba8 -> ARGB8888 requires ShaderBlit (GPU attachment swizzle).
    let cross_plan = plan(wgpu::TextureFormat::Rgba8Unorm, argb).expect("Rgba8 -> AR24");
    assert_eq!(cross_plan.strategy, super::CaptureBlitStrategy::ShaderBlit);
    assert!(!cross_plan.force_opaque);

    // sRGB source into UNORM target forces ShaderBlit with encode_srgb = true.
    let srgb_plan = plan(wgpu::TextureFormat::Bgra8UnormSrgb, xbgr).expect("Bgra8Srgb -> XB24");
    assert_eq!(srgb_plan.strategy, super::CaptureBlitStrategy::ShaderBlit);
    assert!(srgb_plan.force_opaque);
    assert!(srgb_plan.encode_srgb);

    dmabuf::assert_plan_usage_limits(both_src, argb, xrgb);
}

#[test]
fn llvmpipe_and_headless_report_empty_capture_dmabuf_formats_and_fail_dmabuf_blit_cleanly() {
    use std::os::fd::AsFd;

    let headless = VulkanHostContext::new_headless_fallback().expect("init headless fallback");
    assert!(
        headless.capture_dmabuf_formats().is_empty(),
        "headless fallback must report empty capture_dmabuf_formats for wl_shm fallback"
    );

    let ctx = capture_context();
    if ctx.capabilities().is_software_rasterizer {
        assert!(
            ctx.capture_dmabuf_formats().is_empty(),
            "llvmpipe software Vulkan must report empty capture_dmabuf_formats"
        );
    }

    // Calling blit_to_dmabuf on a context without DMA-BUF support returns a clean
    // GpuError::DmabufImport so callers fall back to wl_shm without panicking.
    let src = dmabuf::headless_source(&headless);
    let dummy_file = std::fs::File::open("/dev/null").expect("open /dev/null");
    let plane = [DmabufPlaneDesc {
        fd: dummy_file.as_fd(),
        offset: 0,
        stride: 32 * 4,
    }];
    let dst = linear_argb(32, 24, &plane);
    let mut blitter = super::DmabufCaptureBlitter::new();
    assert!(matches!(
        blitter.blit_to_dmabuf(
            &headless,
            &src,
            wgpu::TextureFormat::Rgba8Unorm,
            (32, 24),
            CaptureCropRect::full(32, 24),
            &dst,
            None,
        ),
        Err(GpuError::DmabufImport(_))
    ));
}

#[test]
fn dmabuf_capture_blitter_direct_copy_and_wgsl_shader_blit_are_pixel_exact() {
    let ctx = capture_context();
    let mut fixture = blits::RgbaBlits::new(&ctx, (48, 36), CaptureCropRect::new(7, 5, 29, 23));
    let (_abgr, xrgb) = fixture.check_copy_and_swizzle();
    fixture.check_alpha_after_reset(&xrgb);
}

#[test]
fn dmabuf_capture_blitter_srgb_source_encodes_iec_61966_to_unorm_within_one_lsb() {
    let ctx = capture_context();
    blits::check_srgb_ramps(&ctx, (32, 16), CaptureCropRect::new(4, 2, 16, 12));
}
