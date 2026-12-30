// SPDX-License-Identifier: MIT

use crate::wgpu;
use std::os::fd::AsFd;

use ash::vk;

use super::barriers::{
    build_composited_acquire_barriers, build_composited_release_barriers,
    build_scanout_acquire_barrier, build_scanout_release_barrier,
};
use super::render_tests::{
    assert_rgb, clear_cpu_target, make_live_vulkan_test_scanout_slot, render_loopback,
};
use super::{
    ScanoutContents, ScanoutCpuFallback, ScanoutDmabufDesc, ScanoutModifierCaps, ScanoutSwapchain,
    copy_packed_pixels_to_strided, encode_composited_acquire_barriers,
    encode_composited_release_barriers, encode_scanout_acquire, encode_scanout_release,
    record_composited_acquire_barriers, record_composited_release_barriers,
    scanout_acquire_barrier, scanout_release_barrier, validate_scanout_desc,
    validate_scanout_modifier_props,
};
use crate::client_import::{DmabufPlaneDesc, tests::make_live_vulkan_test_dmabuf_tex};
use crate::device::VulkanHostContext;
use crate::dmabuf_bridge::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DmabufPanelTarget,
};
use crate::error::GpuError;
use crate::format_table::{
    DRM_FORMAT_ABGR16161616F, DRM_FORMAT_ARGB2101010, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888,
    DRM_FORMAT_XRGB2101010,
};

fn dummy_memfd(name: &str) -> std::os::fd::OwnedFd {
    rustix::fs::memfd_create(name, rustix::fs::MemfdFlags::CLOEXEC)
        .expect("create dummy memfd for scanout validation test")
}

#[test]
fn validate_scanout_desc_rejects_invalid_dimensions_formats_and_planes() {
    let fd = dummy_memfd("kylver-scanout-val");
    let plane = DmabufPlaneDesc {
        fd: fd.as_fd(),
        offset: 0,
        stride: 256,
    };

    let valid = ScanoutDmabufDesc {
        width: 64,
        height: 64,
        fourcc: DRM_FORMAT_XRGB8888,
        modifier: DRM_FORMAT_MOD_LINEAR,
        planes: &[plane],
    };
    assert_invalid_dimensions(valid, plane);
    for fourcc in [u32::from_le_bytes(*b"NV12"), DRM_FORMAT_ARGB2101010] {
        assert_invalid_scanout(ScanoutDmabufDesc { fourcc, ..valid });
    }
    assert_invalid_scanout(ScanoutDmabufDesc {
        planes: &[],
        ..valid
    });
    assert_invalid_scanout(ScanoutDmabufDesc {
        planes: &[plane; 5],
        ..valid
    });
    assert_invalid_scanout(ScanoutDmabufDesc {
        planes: &[DmabufPlaneDesc {
            stride: 128,
            ..plane
        }],
        ..valid
    });
    // Valid XRGB8888 linear descriptor passes.
    let info = validate_scanout_desc(&valid, 8192, false).expect("valid XRGB8888 scanout desc");
    assert_eq!(info.wgpu_format, wgpu::TextureFormat::Bgra8Unorm);

    // XR30/AR30 require `allow_swap_rb = true`.
    for fourcc in [DRM_FORMAT_ARGB2101010, DRM_FORMAT_XRGB2101010] {
        let swap_desc = ScanoutDmabufDesc { fourcc, ..valid };
        assert_invalid_scanout(swap_desc);
        let swap_info =
            validate_scanout_desc(&swap_desc, 8192, true).expect("swap_rb allowed for HDR");
        assert!(swap_info.swaps_red_blue());
        assert_eq!(swap_info.wgpu_format, wgpu::TextureFormat::Rgb10a2Unorm);
    }

    // AB4H uses 8 bytes/pixel so width * 4 stride (256) is rejected while width * 8 (512) passes.
    let fp16_short = ScanoutDmabufDesc {
        fourcc: DRM_FORMAT_ABGR16161616F,
        ..valid
    };
    assert_invalid_scanout(fp16_short);
    let fp16_valid = ScanoutDmabufDesc {
        fourcc: DRM_FORMAT_ABGR16161616F,
        planes: &[DmabufPlaneDesc {
            stride: 64 * 8,
            ..plane
        }],
        ..valid
    };
    let fp16_info = validate_scanout_desc(&fp16_valid, 8192, false).expect("valid AB4H desc");
    assert_eq!(fp16_info.bytes_per_pixel, 8);
    assert_eq!(fp16_info.wgpu_format, wgpu::TextureFormat::Rgba16Float);
}

#[test]
fn swap_rb_fallback_tiling_requires_color_attachment_on_both_formats() {
    use super::import::swap_rb_tiling_supports_color_attachment;

    let color = vk::FormatFeatureFlags::COLOR_ATTACHMENT;
    let sampled = vk::FormatFeatureFlags::SAMPLED_IMAGE;
    let both_linear = vk::FormatProperties {
        linear_tiling_features: color,
        optimal_tiling_features: sampled,
        buffer_features: vk::FormatFeatureFlags::empty(),
    };
    let only_optimal = vk::FormatProperties {
        linear_tiling_features: sampled,
        optimal_tiling_features: color,
        buffer_features: vk::FormatFeatureFlags::empty(),
    };
    let both_tilings = vk::FormatProperties {
        linear_tiling_features: color,
        optimal_tiling_features: color,
        buffer_features: vk::FormatFeatureFlags::empty(),
    };

    assert!(swap_rb_tiling_supports_color_attachment(
        &both_linear,
        &both_tilings,
        vk::ImageTiling::LINEAR
    ));
    assert!(!swap_rb_tiling_supports_color_attachment(
        &both_linear,
        &only_optimal,
        vk::ImageTiling::LINEAR
    ));
    assert!(!swap_rb_tiling_supports_color_attachment(
        &both_linear,
        &both_tilings,
        vk::ImageTiling::OPTIMAL
    ));
    assert!(swap_rb_tiling_supports_color_attachment(
        &only_optimal,
        &both_tilings,
        vk::ImageTiling::OPTIMAL
    ));
}

#[test]
fn validate_scanout_modifier_props_checks_color_attachment_planes_and_disjoint() {
    let props = [
        vk::DrmFormatModifierPropertiesEXT {
            drm_format_modifier: DRM_FORMAT_MOD_LINEAR,
            drm_format_modifier_plane_count: 1,
            drm_format_modifier_tiling_features: vk::FormatFeatureFlags::COLOR_ATTACHMENT
                | vk::FormatFeatureFlags::SAMPLED_IMAGE
                | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR
                | vk::FormatFeatureFlags::TRANSFER_SRC,
        },
        vk::DrmFormatModifierPropertiesEXT {
            drm_format_modifier: 0x0100_0000_0000_0001,
            drm_format_modifier_plane_count: 2,
            drm_format_modifier_tiling_features: vk::FormatFeatureFlags::COLOR_ATTACHMENT
                | vk::FormatFeatureFlags::TRANSFER_SRC,
        },
        vk::DrmFormatModifierPropertiesEXT {
            drm_format_modifier: 0x0100_0000_0000_0002,
            drm_format_modifier_plane_count: 1,
            drm_format_modifier_tiling_features: vk::FormatFeatureFlags::SAMPLED_IMAGE,
        },
        vk::DrmFormatModifierPropertiesEXT {
            drm_format_modifier: 0x0100_0000_0000_0003,
            drm_format_modifier_plane_count: 2,
            drm_format_modifier_tiling_features: vk::FormatFeatureFlags::COLOR_ATTACHMENT
                | vk::FormatFeatureFlags::DISJOINT,
        },
        vk::DrmFormatModifierPropertiesEXT {
            drm_format_modifier: 0x0100_0000_0000_0004,
            drm_format_modifier_plane_count: 1,
            drm_format_modifier_tiling_features: vk::FormatFeatureFlags::COLOR_ATTACHMENT
                | vk::FormatFeatureFlags::SAMPLED_IMAGE,
        },
    ];

    // Full-featured linear modifier passes with sampled (with linear filter) + transfer_src.
    assert_eq!(
        validate_scanout_modifier_props(DRM_FORMAT_MOD_LINEAR, 1, false, &props)
            .expect("linear modifier valid"),
        ScanoutModifierCaps {
            supports_sampled: true,
            supports_transfer_src: true,
        }
    );

    // Two-plane modifier without SAMPLED_IMAGE passes with supports_sampled = false.
    assert_eq!(
        validate_scanout_modifier_props(0x0100_0000_0000_0001, 2, false, &props)
            .expect("two-plane modifier valid"),
        ScanoutModifierCaps {
            supports_sampled: false,
            supports_transfer_src: true,
        }
    );

    // SAMPLED_IMAGE without SAMPLED_IMAGE_FILTER_LINEAR disables supports_sampled.
    assert_eq!(
        validate_scanout_modifier_props(0x0100_0000_0000_0004, 1, false, &props)
            .expect("renderable modifier without linear filter remains valid"),
        ScanoutModifierCaps {
            supports_sampled: false,
            supports_transfer_src: false,
        }
    );

    assert_modifier_planes(&props);
    // Modifier lacking COLOR_ATTACHMENT fails.
    assert!(matches!(
        validate_scanout_modifier_props(0x0100_0000_0000_0002, 1, false, &props),
        Err(GpuError::ScanoutTarget(_))
    ));

    // Unknown modifier fails.
    assert!(matches!(
        validate_scanout_modifier_props(0xDEAD_BEEF, 1, false, &props),
        Err(GpuError::ScanoutTarget(_))
    ));
}

#[test]
fn scanout_swapchain_rejects_headless_fallback_and_tracks_len_clear() {
    let ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback ctx");
    let mut swapchain = ScanoutSwapchain::new();
    assert_eq!(swapchain.len(), 0);
    assert!(swapchain.is_empty());
    assert!(swapchain.get_slot(1).is_none());

    let fd = dummy_memfd("kylver-scanout-headless");
    let desc = ScanoutDmabufDesc {
        width: 64,
        height: 64,
        fourcc: DRM_FORMAT_XRGB8888,
        modifier: DRM_FORMAT_MOD_INVALID,
        planes: &[DmabufPlaneDesc {
            fd: fd.as_fd(),
            offset: 16,
            stride: 256,
        }],
    };
    assert!(matches!(
        swapchain.import_slot(&ctx, 1, &desc),
        Err(GpuError::ScanoutTarget(_))
    ));
    assert_eq!(swapchain.len(), 0);

    // DeviceLost takes precedence before import.
    ctx.mark_lost();
    assert!(matches!(
        swapchain.import_slot(&ctx, 1, &desc),
        Err(GpuError::DeviceLost)
    ));

    swapchain.clear();
    assert!(swapchain.is_empty());
}

#[test]
fn scanout_swapchain_get_slot_arc_retains_slot_across_clear_and_remove() {
    use std::sync::Arc;

    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Arc<super::ScanoutSlot>>();

    let ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback ctx");
    let slot = Arc::new(make_live_vulkan_test_scanout_slot(&ctx));
    let key = slot.slot_key();
    let mut swapchain = ScanoutSwapchain::new();
    swapchain.push_slot_for_test(Arc::clone(&slot));

    let pinned = swapchain
        .get_slot_arc(key)
        .expect("get_slot_arc must find slot");
    assert!(Arc::ptr_eq(&pinned, &slot));
    assert_eq!(Arc::strong_count(&pinned), 3);
    assert!(std::ptr::eq(
        swapchain
            .get_slot(key)
            .expect("get_slot must borrow same slot"),
        pinned.as_ref()
    ));

    assert!(swapchain.remove_slot(key));
    assert!(swapchain.get_slot(key).is_none());
    assert!(swapchain.get_slot_arc(key).is_none());
    assert_eq!(Arc::strong_count(&pinned), 2);
    assert_eq!(pinned.slot_key(), key);

    swapchain.push_slot_for_test(Arc::clone(&slot));
    swapchain.clear();
    assert!(swapchain.is_empty());
    assert_eq!(Arc::strong_count(&pinned), 2);
    assert_eq!(pinned.size(), (8, 8));
}

#[test]
fn scanout_barriers_honor_queue_family_and_layout_transitions() {
    let img = vk::Image::null();
    let acq = scanout_acquire_barrier(img, 2, ScanoutContents::Discard);
    assert_eq!(acq.old_layout, vk::ImageLayout::UNDEFINED);
    assert_eq!(acq.new_layout, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
    assert_families(&acq, vk::QUEUE_FAMILY_FOREIGN_EXT, 2);

    // A slot holding a frame is acquired from the layout its release left it in, never from
    // UNDEFINED, so damage-clipped LoadOp::Load rendering keeps untouched pixels.
    let acq_keep = scanout_acquire_barrier(img, 2, ScanoutContents::Preserve);
    assert_eq!(acq_keep.old_layout, rel_layout_after_release());
    assert_eq!(
        acq_keep.new_layout,
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    );
    assert_families(&acq_keep, vk::QUEUE_FAMILY_FOREIGN_EXT, 2);

    let rel = scanout_release_barrier(img, 2);
    assert_eq!(rel.old_layout, vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
    assert_eq!(rel.new_layout, vk::ImageLayout::GENERAL);
    assert_families(&rel, 2, vk::QUEUE_FAMILY_FOREIGN_EXT);

    // IGNORED must set both src and dst queue family indices to IGNORED (VUID 04070).
    let acq_ign =
        build_scanout_acquire_barrier(img, vk::QUEUE_FAMILY_IGNORED, 2, ScanoutContents::Discard);
    assert_eq!(acq_ign.src_queue_family_index, vk::QUEUE_FAMILY_IGNORED);
    assert_eq!(acq_ign.dst_queue_family_index, vk::QUEUE_FAMILY_IGNORED);

    let rel_ign = build_scanout_release_barrier(img, vk::QUEUE_FAMILY_IGNORED, 2);
    assert_eq!(rel_ign.src_queue_family_index, vk::QUEUE_FAMILY_IGNORED);
    assert_eq!(rel_ign.dst_queue_family_index, vk::QUEUE_FAMILY_IGNORED);
}

#[test]
fn scanout_cpu_fallback_renders_reads_back_and_copies_to_strided_buffer() {
    let ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback ctx");
    let mut fallback = ScanoutCpuFallback::new();
    assert!(fallback.target_texture().is_none());

    let width = 16_u32;
    let height = 8_u32;
    {
        let (_tex, view) = fallback
            .ensure_target(&ctx, width, height, wgpu::TextureFormat::Bgra8Unorm)
            .expect("allocate CPU fallback target");
        clear_cpu_target(&ctx, view);
    }

    let rgba = fallback.readback_rgba(&ctx).expect("readback RGBA");
    assert_eq!(rgba.len(), (width * height * 4) as usize);
    assert_rgb(&rgba, [64, 128, 191]);
    assert_eq!(rgba[3], 255);

    let xrgb = fallback
        .readback_for_fourcc(&ctx, DRM_FORMAT_XRGB8888)
        .expect("readback XRGB8888");
    for (index, channel) in [rgba[2], rgba[1], rgba[0]].into_iter().enumerate() {
        assert_eq!(xrgb[index], channel);
    }
    assert_eq!(xrgb[3], 255);

    let xbgr = fallback
        .readback_for_fourcc(&ctx, DRM_FORMAT_XBGR8888)
        .expect("readback XBGR8888");
    assert_eq!(xbgr, rgba);

    // Copy packed pixels into a padded strided buffer (stride = 128 bytes vs row_bytes = 64).
    let stride = 128_u32;
    let mut dst = vec![0xEE_u8; (stride * height) as usize];
    copy_packed_pixels_to_strided(&xrgb, width, height, &mut dst, stride).expect("strided copy");
    assert_strided_rows(&dst, &xrgb);

    // Reject under-sized stride.
    assert!(matches!(
        copy_packed_pixels_to_strided(&xrgb, width, height, &mut dst, 32),
        Err(GpuError::ScanoutTarget(_))
    ));

    fallback.clear();
    assert!(fallback.target_texture().is_none());
}

#[test]
fn scanout_swapchain_hardware_dmabuf_loopback_renders_and_verifies_pixels() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    if !ctx.supports_dmabuf_export() {
        // Software rasterizer (llvmpipe) lacks hardware DMA-BUF external memory; skip loopback.
        return;
    }

    // Non-zero offset fallback check when modifier is INVALID.
    let fd = dummy_memfd("kylver-scanout-nonzero-off");
    let mut swapchain = ScanoutSwapchain::new();
    let bad_offset_desc = ScanoutDmabufDesc {
        width: 32,
        height: 32,
        fourcc: DRM_FORMAT_ABGR8888,
        modifier: DRM_FORMAT_MOD_INVALID,
        planes: &[DmabufPlaneDesc {
            fd: fd.as_fd(),
            offset: 64,
            stride: 128,
        }],
    };
    assert!(matches!(
        swapchain.import_slot(&ctx, 999, &bad_offset_desc),
        Err(GpuError::ScanoutTarget(_))
    ));

    // Allocate an exportable DMA-BUF target and re-import it as a renderable ScanoutSlot.
    let width = 64_u32;
    let height = 32_u32;
    let exported = DmabufPanelTarget::new(&ctx, width, height).expect("allocate DmabufPanelTarget");
    let dmabuf = exported.dmabuf();
    let desc = ScanoutDmabufDesc {
        width: dmabuf.width,
        height: dmabuf.height,
        fourcc: dmabuf.fourcc,
        modifier: dmabuf.modifier,
        planes: &[DmabufPlaneDesc {
            fd: dmabuf.as_fd(),
            offset: dmabuf.offset,
            stride: dmabuf.stride,
        }],
    };

    // An exportable linear panel buffer can be sampleable but not renderable.
    // Check the device's advertised capabilities independently of the import result.
    let caps = ctx
        .drm_format_modifiers()
        .iter()
        .find(|entry| entry.fourcc == desc.fourcc && entry.modifier == desc.modifier);
    let imported = swapchain.import_slot(&ctx, 7, &desc);
    if caps.is_some_and(|entry| !entry.renderable) {
        assert!(matches!(imported, Err(GpuError::ScanoutTarget(message))
            if message.contains("VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT")));
        assert!(swapchain.is_empty());
        return;
    }
    let slot = imported.expect("import exported DMA-BUF as ScanoutSlot");
    assert_eq!(slot.slot_key(), 7);
    assert_eq!(slot.size(), (width, height));
    assert!(!slot.swaps_red_blue());
    assert_eq!(swapchain.len(), 1);

    // Cache hit must return existing slot without growing swapchain.
    let _cached = swapchain
        .import_slot(&ctx, 7, &desc)
        .expect("cached ScanoutSlot hit");
    assert_eq!(swapchain.len(), 1);

    let slot = swapchain.get_slot(7).expect("slot 7 cached");
    render_loopback(&ctx, slot, width, height);
    swapchain.clear();
    assert_eq!(swapchain.len(), 0);
    assert!(swapchain.is_empty());
}

#[test]
fn import_slot_with_swap_rb_gates_xr30_and_disallows_sdr_cache_reuse() {
    use crate::format_table::DRM_FORMAT_XRGB2101010;

    let ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback ctx");
    let fd = dummy_memfd("kylver-scanout-xr30-gate");
    let xr30_desc = ScanoutDmabufDesc {
        width: 64,
        height: 32,
        fourcc: DRM_FORMAT_XRGB2101010,
        modifier: DRM_FORMAT_MOD_INVALID,
        planes: &[DmabufPlaneDesc {
            fd: fd.as_fd(),
            offset: 0,
            stride: 256,
        }],
    };

    let mut swapchain = ScanoutSwapchain::new();
    let sdr_err = swapchain
        .import_slot(&ctx, 11, &xr30_desc)
        .expect_err("default import_slot must reject XR30 (allow_swap_rb=false)");
    assert!(
        matches!(&sdr_err, GpuError::ScanoutTarget(msg) if msg.contains("red/blue channel swizzle")),
        "expected allow_swap_rb rejection, got: {sdr_err}"
    );

    // Passing `allow_swap_rb = true` must advance past the swap-R/B policy check into modifier /
    // external-memory import (which fails on headless fallback rather than the swap-R/B gate).
    let hdr_err = swapchain
        .import_slot_with_swap_rb(&ctx, 11, &xr30_desc, true)
        .expect_err("headless fallback cannot back a real Vulkan DMA-BUF import");
    assert!(
        matches!(&hdr_err, GpuError::ScanoutTarget(msg) if !msg.contains("red/blue channel swizzle")),
        "expected HDR XR30 validation to pass swap-R/B check, got: {hdr_err}"
    );
    assert!(swapchain.is_empty());
}

#[test]
fn composited_barrier_batches_merge_scanout_and_client_dmabufs_and_deduplicate() {
    use ash::vk::Handle;

    let scanout_img = vk::Image::from_raw(0x1001);
    let client_a = vk::Image::from_raw(0x2001);
    let client_b = vk::Image::from_raw(0x2002);
    let qf = 1_u32;

    assert_empty_batches(qf);
    assert_scanout_batches(scanout_img, qf);
    // 3. Merged scanout + client DMA-BUF batch combines both into ONE vkCmdPipelineBarrier,
    //    deduplicating repeated client images and any collision with the scanout image.
    let merged_acq = build_composited_acquire_barriers(
        Some((scanout_img, ScanoutContents::Discard)),
        &[client_a, scanout_img, client_a, client_b, vk::Image::null()],
        vk::QUEUE_FAMILY_FOREIGN_EXT,
        qf,
    )
    .expect("merged acquire batch");
    assert_stages(
        &merged_acq,
        vk::PipelineStageFlags::TOP_OF_PIPE,
        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
            | vk::PipelineStageFlags::FRAGMENT_SHADER
            | vk::PipelineStageFlags::COMPUTE_SHADER,
    );
    assert_eq!(merged_acq.barriers.len(), 3);
    assert_image_layout(
        &merged_acq.barriers[0],
        scanout_img,
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
    );
    assert_image_layout(
        &merged_acq.barriers[1],
        client_a,
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
    );
    assert_eq!(merged_acq.barriers[2].image, client_b);

    let merged_rel = build_composited_release_barriers(
        Some(scanout_img),
        &[client_a, scanout_img, client_a, client_b],
        vk::QUEUE_FAMILY_IGNORED,
        qf,
    )
    .expect("merged release batch");
    assert_stages(
        &merged_rel,
        vk::PipelineStageFlags::FRAGMENT_SHADER
            | vk::PipelineStageFlags::COMPUTE_SHADER
            | vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
    );
    assert_eq!(merged_rel.barriers.len(), 3);
    for (idx, image) in [client_a, client_b, scanout_img].into_iter().enumerate() {
        assert_eq!(merged_rel.barriers[idx].image, image);
    }
    for barrier in &merged_rel.barriers {
        assert_eq!(barrier.new_layout, vk::ImageLayout::GENERAL);
        assert_eq!(barrier.src_queue_family_index, vk::QUEUE_FAMILY_IGNORED);
        assert_eq!(barrier.dst_queue_family_index, vk::QUEUE_FAMILY_IGNORED);
    }
}

#[test]
fn encode_composited_barriers_live_vulkan_records_merged_pre_and_post_encoders() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    if ctx.interop().is_none() {
        return;
    }

    // Zero scanout slot + zero DMA-BUF textures must return None without allocating encoders.
    assert!(encode_composited_acquire_barriers(&ctx, None, &[]).is_none());
    assert!(encode_composited_release_barriers(&ctx, None, &[]).is_none());

    let slot = make_live_vulkan_test_scanout_slot(&ctx);
    let client_a = make_live_vulkan_test_dmabuf_tex(&ctx, 1);
    let client_b = make_live_vulkan_test_dmabuf_tex(&ctx, 2);

    if !ctx.supports_dmabuf_export() {
        // Software Vulkan (`llvmpipe`) executes QUEUE_FAMILY_IGNORED barriers live on regular
        // Vulkan images: verify acquire -> clear -> release in a single encoder executes cleanly.
        let mut enc = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-merged-frame"),
            });
        assert!(
            record_composited_acquire_barriers(
                &ctx,
                &mut enc,
                Some(&slot),
                &[&client_a, &client_a, &client_b],
            ),
            "merged pre-scene acquire barrier must be recorded"
        );
        record_merged_clear(&mut enc, slot.view());
        assert!(
            record_composited_release_barriers(
                &ctx,
                &mut enc,
                Some(&slot),
                &[&client_a, &client_a, &client_b],
            ),
            "merged post-scene release barrier must be recorded"
        );
        let sub = ctx.queue().submit([enc.finish()]);
        ctx.device()
            .poll(wgpu::PollType::Wait {
                submission_index: Some(sub),
                timeout: None,
            })
            .expect("merged 3-command-buffer submission must complete cleanly");
    }

    // GPU_LOST must short-circuit merged barrier recording/encoding without panicking.
    ctx.mark_lost();
    assert!(encode_composited_acquire_barriers(&ctx, Some(&slot), &[&client_a]).is_none());
    assert!(encode_composited_release_barriers(&ctx, Some(&slot), &[&client_a]).is_none());
    let mut lost_enc = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-test-lost-merged"),
        });
    assert!(!record_composited_acquire_barriers(
        &ctx,
        &mut lost_enc,
        Some(&slot),
        &[&client_a]
    ));
    assert!(!record_composited_release_barriers(
        &ctx,
        &mut lost_enc,
        Some(&slot),
        &[&client_a]
    ));
}

fn assert_invalid_dimensions(valid: ScanoutDmabufDesc<'_>, plane: DmabufPlaneDesc<'_>) {
    let zero_w = ScanoutDmabufDesc { width: 0, ..valid };
    assert!(matches!(
        validate_scanout_desc(&zero_w, 8192, false),
        Err(GpuError::InvalidDimensions {
            width: 0,
            height: 64
        })
    ));

    let zero_h = ScanoutDmabufDesc { height: 0, ..valid };
    assert!(matches!(
        validate_scanout_desc(&zero_h, 8192, false),
        Err(GpuError::InvalidDimensions {
            width: 64,
            height: 0
        })
    ));

    // Exceeding max texture dimension rejected.
    let too_large = ScanoutDmabufDesc {
        width: 9000,
        planes: &[DmabufPlaneDesc {
            stride: 9000 * 4,
            ..plane
        }],
        ..valid
    };
    assert!(matches!(
        validate_scanout_desc(&too_large, 8192, false),
        Err(GpuError::InvalidDimensions { .. })
    ));
}

fn assert_invalid_scanout(desc: ScanoutDmabufDesc<'_>) {
    assert!(matches!(
        validate_scanout_desc(&desc, 8192, false),
        Err(GpuError::ScanoutTarget(_))
    ));
}

fn assert_modifier_planes(props: &[vk::DrmFormatModifierPropertiesEXT]) {
    // Plane count mismatch fails.
    assert!(matches!(
        validate_scanout_modifier_props(0x0100_0000_0000_0001, 1, false, props),
        Err(GpuError::ScanoutTarget(_))
    ));

    // Disjoint planes without DISJOINT feature fails.
    assert!(matches!(
        validate_scanout_modifier_props(0x0100_0000_0000_0001, 2, true, props),
        Err(GpuError::ScanoutTarget(_))
    ));

    // Disjoint planes with DISJOINT feature passes.
    assert_eq!(
        validate_scanout_modifier_props(0x0100_0000_0000_0003, 2, true, props)
            .expect("disjoint modifier valid"),
        ScanoutModifierCaps {
            supports_sampled: false,
            supports_transfer_src: false,
        }
    );
}

fn assert_families(barrier: &vk::ImageMemoryBarrier<'_>, src: u32, dst: u32) {
    assert_eq!(barrier.src_queue_family_index, src);
    assert_eq!(barrier.dst_queue_family_index, dst);
}

fn assert_strided_rows(dst: &[u8], xrgb: &[u8]) {
    assert_eq!(&dst[0..4], &xrgb[0..4]);
    assert_eq!(dst[64], 0xEE); // padding untouched
    assert_eq!(&dst[128..132], &xrgb[64..68]);
}

fn assert_empty_batches(qf: u32) {
    // 1. Neither scanout nor client images -> None (skips allocating any CommandEncoder).
    assert!(
        build_composited_acquire_barriers(None, &[], vk::QUEUE_FAMILY_FOREIGN_EXT, qf).is_none()
    );
    assert!(
        build_composited_release_barriers(None, &[], vk::QUEUE_FAMILY_FOREIGN_EXT, qf).is_none()
    );
    assert!(
        build_composited_acquire_barriers(
            Some((vk::Image::null(), ScanoutContents::Preserve)),
            &[vk::Image::null()],
            vk::QUEUE_FAMILY_FOREIGN_EXT,
            qf,
        )
        .is_none()
    );
}

fn assert_scanout_batches(scanout_img: vk::Image, qf: u32) {
    // 2. Scanout-only batch uses COLOR_ATTACHMENT_OUTPUT only.
    let scanout_only_acq = build_composited_acquire_barriers(
        Some((scanout_img, ScanoutContents::Discard)),
        &[],
        vk::QUEUE_FAMILY_FOREIGN_EXT,
        qf,
    )
    .expect("scanout-only acquire batch");
    assert_stages(
        &scanout_only_acq,
        vk::PipelineStageFlags::TOP_OF_PIPE,
        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
    );
    assert_eq!(scanout_only_acq.barriers.len(), 1);
    assert_eq!(scanout_only_acq.barriers[0].image, scanout_img);

    let scanout_only_rel =
        build_composited_release_barriers(Some(scanout_img), &[], vk::QUEUE_FAMILY_FOREIGN_EXT, qf)
            .expect("scanout-only release batch");
    assert_stages(
        &scanout_only_rel,
        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
    );
    assert_eq!(scanout_only_rel.barriers.len(), 1);
    assert_eq!(scanout_only_rel.barriers[0].image, scanout_img);
}

fn assert_stages(
    batch: &super::barriers::CompositedBarrierBatch,
    src: vk::PipelineStageFlags,
    dst: vk::PipelineStageFlags,
) {
    assert_eq!(batch.src_stage_mask, src);
    assert_eq!(batch.dst_stage_mask, dst);
}

fn assert_image_layout(
    barrier: &vk::ImageMemoryBarrier<'_>,
    image: vk::Image,
    layout: vk::ImageLayout,
) {
    assert_eq!(barrier.image, image);
    assert_eq!(barrier.new_layout, layout);
}

fn rel_layout_after_release() -> vk::ImageLayout {
    scanout_release_barrier(vk::Image::null(), 2).new_layout
}

#[test]
fn composited_acquire_preserves_scanout_contents_once_a_frame_was_released() {
    use ash::vk::Handle;

    let scanout_img = vk::Image::from_raw(0x3003);
    let qf = 1_u32;
    let acquire = |contents| {
        build_composited_acquire_barriers(
            Some((scanout_img, contents)),
            &[],
            vk::QUEUE_FAMILY_FOREIGN_EXT,
            qf,
        )
        .expect("scanout acquire batch")
        .barriers[0]
            .old_layout
    };
    assert_eq!(
        acquire(ScanoutContents::Discard),
        vk::ImageLayout::UNDEFINED
    );
    assert_eq!(
        acquire(ScanoutContents::Preserve),
        rel_layout_after_release()
    );
}

#[test]
fn scanout_slot_holds_defined_contents_only_after_a_release_is_encoded() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    if ctx.interop().is_none() {
        return;
    }
    let slot = make_live_vulkan_test_scanout_slot(&ctx);
    assert!(!slot.has_defined_contents(), "a fresh slot holds no frame");

    let _acquire = encode_composited_acquire_barriers(&ctx, Some(&slot), &[]);
    assert!(
        !slot.has_defined_contents(),
        "acquiring alone must not mark the slot as holding a frame"
    );

    let release = encode_composited_release_barriers(&ctx, Some(&slot), &[]);
    assert!(release.is_some(), "release encoder must be produced");
    assert!(
        slot.has_defined_contents(),
        "a released slot must be acquired preserving its pixels next time"
    );

    slot.rollback_contents_defined(false);
    assert!(
        !slot.has_defined_contents(),
        "rolling back a failed first-frame submit must reset contents_defined"
    );

    let _release_again = encode_composited_release_barriers(&ctx, Some(&slot), &[]);
    assert!(slot.has_defined_contents());
    slot.rollback_contents_defined(true);
    assert!(
        slot.has_defined_contents(),
        "rolling back a failed submit for an already-defined slot must preserve contents_defined"
    );
}

fn record_merged_clear(enc: &mut wgpu::CommandEncoder, view: &wgpu::TextureView) {
    let _pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("kylver-test-merged-clear"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color {
                    r: 0.1,
                    g: 0.5,
                    b: 0.9,
                    a: 1.0,
                }),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    });
}

fn wait_submission(ctx: &VulkanHostContext, sub: wgpu::SubmissionIndex, label: &str) {
    ctx.device()
        .poll(wgpu::PollType::Wait {
            submission_index: Some(sub),
            timeout: None,
        })
        .expect(label);
}

#[test]
fn restore_color_target_bridges_sampling_and_copy_src_before_release_barrier() {
    use super::barriers::transition_texture_to_color_target;
    use crate::compositor::readback_texture_rgba;

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    if ctx.interop().is_none() {
        return;
    }
    let slot = super::render_tests::make_live_vulkan_test_scanout_slot_with_sampling(&ctx, true);

    let acq1 = encode_scanout_acquire(&ctx, &slot).expect("frame 1 acquire");
    let mut enc1 = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-test-blur-leave-resource"),
        });
    {
        let _pass = enc1.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("kylver-test-clear-red"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: slot.view(),
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::RED),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }
    enc1.transition_resources(
        std::iter::empty(),
        std::iter::once(wgpu::TextureTransition {
            texture: slot.texture(),
            selector: None,
            state: wgpu::TextureUses::RESOURCE,
        }),
    );
    transition_texture_to_color_target(&mut enc1, slot.texture());
    assert!(
        super::barriers::record_scanout_release(&ctx, &mut enc1, &slot),
        "frame 1 release"
    );
    let sub1 = ctx.queue().submit([acq1, enc1.finish()]);
    wait_submission(&ctx, sub1, "wait frame 1");
    assert!(slot.has_defined_contents());

    let acq2 = encode_scanout_acquire(&ctx, &slot).expect("frame 2 acquire");
    let _sub2 = ctx.queue().submit([acq2]);
    let pixels = readback_texture_rgba(&ctx, slot.texture(), 8, 8).expect("capture readback");
    assert_rgb(&pixels, [255, 0, 0]);
    let rel2 = encode_scanout_release(&ctx, &slot).expect("frame 2 release");
    let sub3 = ctx.queue().submit([rel2]);
    wait_submission(&ctx, sub3, "wait frame 2");

    let copy_only = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("kylver-test-copy-only"),
        size: wgpu::Extent3d {
            width: 4,
            height: 4,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let mut noop_enc = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-test-noop-transition"),
        });
    transition_texture_to_color_target(&mut noop_enc, &copy_only);
    let _ = noop_enc.finish();
}
