// SPDX-License-Identifier: MIT

use std::os::fd::AsFd;
use std::sync::mpsc;

use ash::vk;

use super::{
    ClientBufferId, ClientDmabufDesc, DEFAULT_SINGLE_PIXEL_CACHE_CAPACITY, DmabufImportCache,
    DmabufPlaneDesc, ImportedClientTexture, ShmTextureCache, SinglePixelTextureCache,
    build_external_queue_acquire_barrier, build_external_queue_release_barrier,
    collect_unique_dmabuf_images, encode_foreign_queue_acquire, encode_foreign_queue_release,
    foreign_queue_acquire_barrier, foreign_queue_release_barrier, planes_are_disjoint,
    record_foreign_queue_acquire, record_foreign_queue_release, validate_drm_modifier_props,
};
use crate::device::VulkanHostContext;
use crate::dmabuf_bridge::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR,
    DmabufPanelTarget,
};
use crate::error::GpuError;
use crate::format_table::{ShmPixelFormat, fourcc_to_client_format};

mod barriers;
mod dmabuf;
mod sampling;
mod shm;
mod single_pixel;

pub(crate) use barriers::make_live_vulkan_test_dmabuf_tex;
use sampling::{readback_texture_bytes, sample_imported_texture_via_shader};

#[test]
fn shm_texture_cache_full_and_damage_upload_handles_padded_stride_resize_and_eviction() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut cache = ShmTextureCache::new();
    assert!(cache.is_empty());
    let mut buffer = shm::PaddedBuffer::gradient();
    let buf_id = buffer.id;
    let gen_1 = buffer.upload(&ctx, &mut cache);
    buffer.damage(&ctx, &mut cache, gen_1);
    shm::check_resize(&ctx, &mut cache, buf_id, gen_1);

    shm::reject_invalid_uploads(&ctx, &mut cache, buf_id);
    shm::check_eviction(&ctx, &mut cache, buf_id);
    // GPU_LOST rejects uploads cleanly.
    ctx.mark_lost();
    assert!(matches!(
        cache.upload_full(&ctx, buf_id, 2, 2, 8, ShmPixelFormat::Argb8888, &[0; 16]),
        Err(GpuError::DeviceLost)
    ));
}

#[test]
fn shm_texture_cache_damage_upload_supports_single_row_and_tight_last_row_slice() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut cache = ShmTextureCache::new();

    // Tightly-sized slice: (height - 1) * stride + width * 4 with no trailing padding on the
    // last row, exercising single-row (height == 1) and bottom-right corner damage rects.
    let width = 6_u32;
    let height = 4_u32;
    let stride = 32_u32; // padded beyond 6 * 4 = 24
    let tight_len = ((height - 1) * stride + width * 4) as usize;
    let mut pixels = vec![0xAA_u8; tight_len];
    for y in 0..height {
        for x in 0..width {
            let off = (y * stride + x * 4) as usize;
            pixels[off..off + 4].copy_from_slice(&[10, 20, 30, 255]);
        }
    }

    let buf_id = ClientBufferId(77);
    let _ = cache
        .upload_full(
            &ctx,
            buf_id,
            width,
            height,
            stride,
            ShmPixelFormat::Abgr8888,
            &pixels,
        )
        .expect("full upload on tight slice");

    // Mutate a single-row interior strip (x=2..5, y=1, h=1) and the bottom-right pixel
    // (x=5, y=3, w=1, h=1), plus an undamaged pixel (0, 0) that must stay unchanged.
    pixels[0..4].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
    for x in 2..5_u32 {
        let off = (stride + x * 4) as usize;
        pixels[off..off + 4].copy_from_slice(&[100, 150, 200, 255]);
    }
    let br_off = (3 * stride + 5 * 4) as usize;
    pixels[br_off..br_off + 4].copy_from_slice(&[250, 50, 25, 255]);

    let entry = cache
        .upload_damage(
            &ctx,
            buf_id,
            width,
            height,
            stride,
            ShmPixelFormat::Abgr8888,
            &pixels,
            &[(2, 1, 3, 1), (5, 3, 1, 1)],
        )
        .expect("single-row and bottom-right damage upload");
    let readback = readback_texture_bytes(&ctx, entry.texture(), width, height);

    assert_eq!(&readback[0..4], &[10, 20, 30, 255]);
    for x in 2..5_u32 {
        let idx = ((width + x) * 4) as usize;
        assert_eq!(&readback[idx..idx + 4], &[100, 150, 200, 255]);
    }
    let br_idx = ((3 * width + 5) * 4) as usize;
    assert_eq!(&readback[br_idx..br_idx + 4], &[250, 50, 25, 255]);
}

#[test]
fn single_pixel_texture_cache_deduplicates_bounds_capacity_and_uploads_exact_rgba() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");

    let default_cache = SinglePixelTextureCache::new();
    assert_eq!(
        default_cache.capacity(),
        DEFAULT_SINGLE_PIXEL_CACHE_CAPACITY
    );
    assert!(default_cache.is_empty());

    assert_eq!(
        SinglePixelTextureCache::rgba8_from_wp_u32(0, 0x8000_0000, u32::MAX, u32::MAX),
        [0, 128, 255, 255]
    );

    let mut cache = SinglePixelTextureCache::with_capacity(3);
    let c1 = [255, 128, 64, 255];
    single_pixel::check_reuse(&ctx, &mut cache, c1);
    single_pixel::check_capacity(&ctx, &mut cache, c1);
    cache.clear();
    assert!(cache.is_empty());

    ctx.mark_lost();
    assert!(matches!(
        cache.get_or_create(&ctx, c1),
        Err(GpuError::DeviceLost)
    ));
}

#[test]
fn dmabuf_import_cache_validates_inputs_and_reports_unsupported_driver() {
    let fallback_ctx =
        VulkanHostContext::new_headless_fallback().expect("init headless fallback ctx");
    assert!(!fallback_ctx.supports_dmabuf_export());

    let memfd =
        rustix::fs::memfd_create(c"kylver-dmabuf-validation", rustix::fs::MemfdFlags::CLOEXEC)
            .expect("create memfd");
    let valid_plane = DmabufPlaneDesc {
        fd: memfd.as_fd(),
        offset: 0,
        stride: 64,
    };

    let mut cache = DmabufImportCache::new();
    assert!(cache.is_empty());
    dmabuf::reject_invalid_geometry(&fallback_ctx, &mut cache, valid_plane);
    dmabuf::reject_invalid_format_and_stride(&fallback_ctx, &mut cache, valid_plane);

    // Valid descriptor against unsupported driver (headless fallback).
    let valid_desc = ClientDmabufDesc {
        width: 16,
        height: 16,
        fourcc: DRM_FORMAT_ARGB8888,
        modifier: DRM_FORMAT_MOD_LINEAR,
        planes: &[valid_plane],
    };
    assert!(matches!(
        cache.get_or_import(&fallback_ctx, ClientBufferId(7), &valid_desc),
        Err(GpuError::DmabufImport(_))
    ));
    assert!(cache.is_empty());
    assert!(!cache.evict(ClientBufferId(7)));

    // GPU_LOST returns DeviceLost before touching validation/import.
    fallback_ctx.mark_lost();
    assert!(matches!(
        cache.get_or_import(&fallback_ctx, ClientBufferId(8), &valid_desc),
        Err(GpuError::DeviceLost)
    ));
}

#[test]
fn foreign_queue_barrier_descriptors_and_noop_behavior() {
    barriers::check_descriptors();

    // On headless fallback (or for non-DMA-BUF textures), recording helpers must be clean no-ops.
    let fallback_ctx =
        VulkanHostContext::new_headless_fallback().expect("init headless fallback ctx");
    let mut shm = ShmTextureCache::new();
    let tex = shm
        .upload_full(
            &fallback_ctx,
            ClientBufferId(1),
            2,
            2,
            8,
            ShmPixelFormat::Abgr8888,
            &[0xFF; 16],
        )
        .expect("upload shm");
    let mut encoder =
        fallback_ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("foreign-queue-noop"),
            });
    assert!(!record_foreign_queue_acquire(
        &fallback_ctx,
        &mut encoder,
        &[tex]
    ));
    assert!(!record_foreign_queue_release(
        &fallback_ctx,
        &mut encoder,
        &[tex]
    ));
    let _ = fallback_ctx.queue().submit(Some(encoder.finish()));
}

#[test]
#[expect(
    unsafe_code,
    reason = "verifying wgpu CommandEncoder::as_hal_mut opens a non-null vk::CommandBuffer on a fresh encoder requires unsafe as_hal_mut and raw_handle"
)]
fn foreign_queue_barriers_record_on_fresh_vulkan_encoder_and_deduplicate() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    if ctx.interop().is_none() {
        return;
    }

    // Verify a brand-new wgpu::CommandEncoder yields a live non-null vk::CommandBuffer via
    // `as_hal_mut` without needing any prior wgpu commands.
    let mut fresh_encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("fresh-encoder-check"),
        });
    let check_non_null = |hal_enc: Option<&mut wgpu_hal::vulkan::CommandEncoder>| -> bool {
        let Some(hal_enc) = hal_enc else {
            return false;
        };
        // SAFETY: `hal_enc` is open in recording state via `wgpu-core`'s `as_hal_mut`.
        let cmd_buf = unsafe { hal_enc.raw_handle() };
        cmd_buf != vk::CommandBuffer::null()
    };
    // SAFETY: `fresh_encoder` is open for recording on `ctx.device()`.
    let opened_non_null =
        unsafe { fresh_encoder.as_hal_mut::<wgpu_hal::api::Vulkan, _, _>(check_non_null) };
    assert!(
        opened_non_null,
        "CommandEncoder::as_hal_mut must open a valid non-null vk::CommandBuffer on a fresh encoder"
    );
    let _ = ctx.queue().submit(Some(fresh_encoder.finish()));

    // Create two real Vulkan textures, verify duplicate deduplication, and record live
    // acquire + release barriers on a fresh Vulkan CommandEncoder.
    let tex_a = make_live_vulkan_test_dmabuf_tex(&ctx, 1);
    let tex_b = make_live_vulkan_test_dmabuf_tex(&ctx, 2);
    let img_a = tex_a.raw_image().expect("real vk::Image A");
    let img_b = tex_b.raw_image().expect("real vk::Image B");
    assert_ne!(img_a, vk::Image::null());
    assert_ne!(img_b, vk::Image::null());
    assert_ne!(img_a, img_b);

    let deduped = collect_unique_dmabuf_images(&[&tex_a, &tex_a, &tex_b, &tex_a]);
    assert_eq!(
        deduped,
        vec![img_a, img_b],
        "collect_unique_dmabuf_images must deduplicate repeated textures while preserving order"
    );

    // On non-external test textures when hardware supports DMA-BUF export, skip submitting
    // foreign-queue barriers on non-external images (the loopback test covers real external
    // DMA-BUF images); on software Vulkan (`llvmpipe`), `QUEUE_FAMILY_IGNORED` barriers are
    // valid on regular images and execute live!
    if !ctx.supports_dmabuf_export() {
        barriers::check_live_barriers(&ctx, &tex_a, &tex_b);
    }

    // GPU_LOST must immediately short-circuit both acquire and release barriers.
    ctx.mark_lost();
    let mut lost_encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("lost-barrier-noop"),
        });
    assert!(!record_foreign_queue_acquire(
        &ctx,
        &mut lost_encoder,
        &[&tex_a]
    ));
    assert!(!record_foreign_queue_release(
        &ctx,
        &mut lost_encoder,
        &[&tex_a]
    ));
}

#[test]
fn validate_drm_modifier_props_checks_support_sampleable_plane_count_and_disjoint() {
    let tiled_mod = 0x0100_0000_0000_0001_u64;
    let non_sampleable_mod = 0x0100_0000_0000_0002_u64;
    let disjoint_mod = 0x0100_0000_0000_0003_u64;
    let sampled_no_linear_mod = 0x0100_0000_0000_0004_u64;
    let sample_linear =
        vk::FormatFeatureFlags::SAMPLED_IMAGE | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR;

    let props = [
        vk::DrmFormatModifierPropertiesEXT::default()
            .drm_format_modifier(DRM_FORMAT_MOD_LINEAR)
            .drm_format_modifier_plane_count(1)
            .drm_format_modifier_tiling_features(sample_linear),
        vk::DrmFormatModifierPropertiesEXT::default()
            .drm_format_modifier(tiled_mod)
            .drm_format_modifier_plane_count(2)
            .drm_format_modifier_tiling_features(sample_linear),
        vk::DrmFormatModifierPropertiesEXT::default()
            .drm_format_modifier(non_sampleable_mod)
            .drm_format_modifier_plane_count(1)
            .drm_format_modifier_tiling_features(vk::FormatFeatureFlags::COLOR_ATTACHMENT),
        vk::DrmFormatModifierPropertiesEXT::default()
            .drm_format_modifier(disjoint_mod)
            .drm_format_modifier_plane_count(2)
            .drm_format_modifier_tiling_features(sample_linear | vk::FormatFeatureFlags::DISJOINT),
        vk::DrmFormatModifierPropertiesEXT::default()
            .drm_format_modifier(sampled_no_linear_mod)
            .drm_format_modifier_plane_count(1)
            .drm_format_modifier_tiling_features(vk::FormatFeatureFlags::SAMPLED_IMAGE),
    ];

    // Valid linear single-plane.
    assert!(validate_drm_modifier_props(DRM_FORMAT_MOD_LINEAR, 1, false, &props).is_ok());

    // Unsupported modifier rejected.
    assert!(matches!(
        validate_drm_modifier_props(0xDEAD_BEEF, 1, false, &props),
        Err(GpuError::DmabufImport(_))
    ));

    // Non-sampleable modifier rejected.
    assert!(matches!(
        validate_drm_modifier_props(non_sampleable_mod, 1, false, &props),
        Err(GpuError::DmabufImport(_))
    ));

    // SAMPLED_IMAGE without SAMPLED_IMAGE_FILTER_LINEAR rejected.
    assert!(matches!(
        validate_drm_modifier_props(sampled_no_linear_mod, 1, false, &props),
        Err(GpuError::DmabufImport(_))
    ));

    dmabuf::check_tiled_planes(&props, tiled_mod, disjoint_mod);
}

#[test]
fn shm_and_dmabuf_reject_overflow_and_max_texture_dimension_exceeded() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let max_dim = ctx.device().limits().max_texture_dimension_2d;

    let mut shm = ShmTextureCache::new();
    let buf_id = ClientBufferId(500);
    shm::reject_oversized_shm(&ctx, &mut shm, buf_id, max_dim);

    shm::reject_huge_stride(&ctx, &mut shm, buf_id, max_dim);
    // DmabufImportCache must also enforce `max_texture_dimension_2d`.
    let memfd = rustix::fs::memfd_create(c"kylver-maxdim-dmabuf", rustix::fs::MemfdFlags::CLOEXEC)
        .expect("create memfd");
    let plane = DmabufPlaneDesc {
        fd: memfd.as_fd(),
        offset: 0,
        stride: (max_dim + 1).saturating_mul(4),
    };
    let oversized = ClientDmabufDesc {
        width: max_dim + 1,
        height: 16,
        fourcc: DRM_FORMAT_ARGB8888,
        modifier: DRM_FORMAT_MOD_LINEAR,
        planes: &[plane],
    };
    let mut dmabuf_cache = DmabufImportCache::new();
    assert!(matches!(
        dmabuf_cache.get_or_import(&ctx, ClientBufferId(501), &oversized),
        Err(GpuError::InvalidDimensions { width, height: 16 }) if width == max_dim + 1
    ));
}

#[test]
fn dmabuf_loopback_export_and_import_preserves_pixels_when_supported() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    if !ctx.supports_dmabuf_export() {
        return;
    }

    let width = 32_u32;
    let height = 16_u32;

    // Verify a non-DMA-BUF FD (regular memfd) is rejected cleanly by Vulkan without leaking
    // the FD or panicking when hardware DMA-BUF import is active.
    let mut cache = DmabufImportCache::new();
    let non_dmabuf_fd =
        rustix::fs::memfd_create(c"kylver-not-a-dmabuf", rustix::fs::MemfdFlags::CLOEXEC)
            .expect("create memfd");
    let bogus_plane = DmabufPlaneDesc {
        fd: non_dmabuf_fd.as_fd(),
        offset: 0,
        stride: width * 4,
    };
    let bogus_desc = ClientDmabufDesc {
        width,
        height,
        fourcc: DRM_FORMAT_ABGR8888,
        modifier: DRM_FORMAT_MOD_LINEAR,
        planes: &[bogus_plane],
    };
    assert!(matches!(
        cache.get_or_import(&ctx, ClientBufferId(76), &bogus_desc),
        Err(GpuError::DmabufImport(_))
    ));
    assert!(cache.is_empty());

    let target = DmabufPanelTarget::new(&ctx, width, height).expect("create DmabufPanelTarget");
    dmabuf::clear_panel(&ctx, &target);

    let exported = target.export_dmabuf().expect("export DMA-BUF");
    let plane = DmabufPlaneDesc {
        fd: exported.as_fd(),
        offset: exported.offset,
        stride: exported.stride,
    };
    let desc = ClientDmabufDesc {
        width: exported.width,
        height: exported.height,
        fourcc: exported.fourcc,
        modifier: exported.modifier,
        planes: &[plane],
    };

    let buf_id = ClientBufferId(77);
    let gen_1 = {
        let imported = cache
            .get_or_import(&ctx, buf_id, &desc)
            .expect("loopback import DMA-BUF");
        dmabuf::check_imported_texture(imported, width, height, &exported);
        dmabuf::check_loopback_pixels(&ctx, imported, width, height);
        imported.generation()
    };

    dmabuf::check_cached_import(&ctx, &mut cache, &desc, (buf_id, gen_1));
}

#[test]
fn planes_are_disjoint_distinguishes_same_and_distinct_objects() {
    let fd_a = rustix::fs::memfd_create(c"kylver-disjoint-a", rustix::fs::MemfdFlags::CLOEXEC)
        .expect("create memfd a");
    let fd_a_dup = rustix::io::fcntl_dupfd_cloexec(&fd_a, 0).expect("dup memfd a");
    let fd_b = rustix::fs::memfd_create(c"kylver-disjoint-b", rustix::fs::MemfdFlags::CLOEXEC)
        .expect("create memfd b");

    let single = [DmabufPlaneDesc {
        fd: fd_a.as_fd(),
        offset: 0,
        stride: 64,
    }];
    assert!(!planes_are_disjoint(&single).expect("single plane"));

    let same_object = [
        DmabufPlaneDesc {
            fd: fd_a.as_fd(),
            offset: 0,
            stride: 64,
        },
        DmabufPlaneDesc {
            fd: fd_a_dup.as_fd(),
            offset: 4096,
            stride: 64,
        },
    ];
    assert!(
        !planes_are_disjoint(&same_object).expect("dup fd refers to same inode"),
        "duplicated FD for the same kernel buffer must not be classified as disjoint"
    );

    let distinct_objects = [
        DmabufPlaneDesc {
            fd: fd_a.as_fd(),
            offset: 0,
            stride: 64,
        },
        DmabufPlaneDesc {
            fd: fd_b.as_fd(),
            offset: 0,
            stride: 64,
        },
    ];
    assert!(
        planes_are_disjoint(&distinct_objects).expect("distinct memfds"),
        "distinct kernel buffers must be classified as disjoint"
    );
}

#[test]
fn single_pixel_cache_get_or_create_with_evicted_reports_displaced_color() {
    let ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback ctx");
    let mut cache = SinglePixelTextureCache::with_capacity(2);

    let (_, evicted_0) = cache
        .get_or_create_with_evicted(&ctx, [1, 2, 3, 255])
        .expect("insert color 0");
    assert_eq!(evicted_0, None);
    let (_, evicted_1) = cache
        .get_or_create_with_evicted(&ctx, [4, 5, 6, 255])
        .expect("insert color 1");
    assert_eq!(evicted_1, None);
    // Cache hit must not evict.
    let (_, evicted_hit) = cache
        .get_or_create_with_evicted(&ctx, [1, 2, 3, 255])
        .expect("hit color 0");
    assert_eq!(evicted_hit, None);
    single_pixel::check_displaced_color(&ctx, &mut cache);
}
