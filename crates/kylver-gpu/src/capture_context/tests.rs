// SPDX-License-Identifier: MIT

use std::os::fd::AsFd;

use ash::vk;

use super::dmabuf::{BoundedLruImageCache, ImportedCaptureImage};
use super::init::choose_compute_queue_family;
use super::*;
use crate::client_import::DmabufPlaneDesc;
use crate::compositor::HDR_OUTPUT_WGSL;
use crate::device::modifiers::collect_planar_candidate_modifiers;
use crate::dmabuf_bridge::DRM_FORMAT_MOD_LINEAR;
use crate::format_table::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ABGR2101010, DRM_FORMAT_ABGR16161616F, DRM_FORMAT_ARGB8888,
    DRM_FORMAT_NV12, DRM_FORMAT_P010, DRM_FORMAT_XBGR8888, DRM_FORMAT_XBGR2101010,
    DRM_FORMAT_XBGR16161616F, DRM_FORMAT_XRGB8888, P010StorageKind, PLANAR_LINEAR_PITCH_ALIGN,
    compute_aliased_linear_planar_layout, fourcc_to_client_format, fourcc_to_planar_capture_format,
    is_planar_capture_fourcc, planar_capture_plane_dimensions,
};
use crate::scanout_target::ScanoutDmabufDesc;

mod gpu_exec;

#[test]
fn fused_capture_shader_compiles_all_variants() {
    for variant in FusedShaderVariant::ALL {
        let spv = compile_fused_capture_spv(variant)
            .unwrap_or_else(|err| panic!("failed to compile {variant:?}: {err}"));
        assert!(!spv.is_empty(), "{variant:?} emitted empty SPIR-V");
        assert_eq!(spv[0], 0x0723_0203, "{variant:?} missing SPIR-V magic");
    }
}

#[test]
fn hdr_output_wgsl_shares_spatial_tpdf_without_duplication() {
    assert_eq!(HDR_COMMON_WGSL.matches("fn spatial_tpdf(").count(), 1);
    assert_eq!(HDR_OUTPUT_WGSL.matches("fn spatial_tpdf(").count(), 1);
    assert_eq!(HDR_OUTPUT_WGSL.matches("fn pcg_hash(").count(), 1);
    assert!(!CAPTURE_FUSED_WGSL.contains("fn spatial_tpdf("));
    let spv = rune_wgsl::compile_to_spv(HDR_OUTPUT_WGSL, &rune_wgsl::SpvOptions::default())
        .expect("HDR_OUTPUT_WGSL must compile via rune-wgsl");
    assert_eq!(spv[0], 0x0723_0203);
}

#[test]
fn fused_capture_uniforms_abi_and_variant_mapping() {
    assert_eq!(size_of::<FusedCaptureUniforms>(), 96);
    assert_eq!(size_of::<FusedCaptureUniforms>() % 16, 0);

    for (fourcc, kind, expected) in [
        (
            DRM_FORMAT_ABGR8888,
            P010StorageKind::Uint16,
            Some(FusedShaderVariant::Rgba8),
        ),
        (
            DRM_FORMAT_XBGR8888,
            P010StorageKind::Uint16,
            Some(FusedShaderVariant::Rgba8),
        ),
        (
            DRM_FORMAT_ARGB8888,
            P010StorageKind::Uint16,
            Some(FusedShaderVariant::Bgra8),
        ),
        (
            DRM_FORMAT_XRGB8888,
            P010StorageKind::Uint16,
            Some(FusedShaderVariant::Bgra8),
        ),
        (
            DRM_FORMAT_ABGR2101010,
            P010StorageKind::Uint16,
            Some(FusedShaderVariant::Rgb10a2),
        ),
        (
            DRM_FORMAT_XBGR2101010,
            P010StorageKind::Uint16,
            Some(FusedShaderVariant::Rgb10a2),
        ),
        (
            DRM_FORMAT_ABGR16161616F,
            P010StorageKind::Uint16,
            Some(FusedShaderVariant::Rgba16Float),
        ),
        (
            DRM_FORMAT_XBGR16161616F,
            P010StorageKind::Uint16,
            Some(FusedShaderVariant::Rgba16Float),
        ),
        (
            DRM_FORMAT_NV12,
            P010StorageKind::Uint16,
            Some(FusedShaderVariant::Nv12),
        ),
        (
            DRM_FORMAT_P010,
            P010StorageKind::Uint16,
            Some(FusedShaderVariant::P010Uint),
        ),
        (
            DRM_FORMAT_P010,
            P010StorageKind::Unorm16,
            Some(FusedShaderVariant::P010Unorm),
        ),
        (0x1234_5678, P010StorageKind::Uint16, None),
    ] {
        assert_eq!(FusedShaderVariant::from_fourcc(fourcc, kind), expected);
    }
}

#[test]
fn choose_compute_queue_family_prefers_dedicated_compute_over_graphics() {
    let shared_and_dedicated = [
        vk::QueueFamilyProperties {
            queue_flags: vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE,
            queue_count: 1,
            ..Default::default()
        },
        vk::QueueFamilyProperties {
            queue_flags: vk::QueueFlags::COMPUTE | vk::QueueFlags::TRANSFER,
            queue_count: 2,
            ..Default::default()
        },
    ];
    assert_eq!(
        choose_compute_queue_family(&shared_and_dedicated),
        Some((1, true))
    );

    let shared_only = [vk::QueueFamilyProperties {
        queue_flags: vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE,
        queue_count: 1,
        ..Default::default()
    }];
    assert_eq!(choose_compute_queue_family(&shared_only), Some((0, false)));

    let transfer_only = [vk::QueueFamilyProperties {
        queue_flags: vk::QueueFlags::TRANSFER,
        queue_count: 1,
        ..Default::default()
    }];
    assert_eq!(choose_compute_queue_family(&transfer_only), None);
}

#[test]
fn aliased_linear_planar_layout_aligns_pitch_and_rejects_invalid() {
    let nv12 = compute_aliased_linear_planar_layout(320, 180, 1).expect("valid NV12 layout");
    assert_eq!(nv12.plane0.offset, 0);
    assert_eq!(nv12.plane0.stride % PLANAR_LINEAR_PITCH_ALIGN, 0);
    assert_eq!(nv12.plane0.stride, 512);
    assert_eq!(nv12.plane1.offset, nv12.plane0.size);
    assert_eq!(nv12.plane1.stride, 512);
    assert_eq!(nv12.total_size, nv12.plane0.size + nv12.plane1.size);

    let p010 = compute_aliased_linear_planar_layout(1920, 1080, 2).expect("valid P010 layout");
    assert_eq!(p010.plane0.stride, 3840);
    assert_eq!(p010.plane0.stride % PLANAR_LINEAR_PITCH_ALIGN, 0);
    assert_eq!(p010.plane1.offset, 3840_u64 * 1080);

    assert!(compute_aliased_linear_planar_layout(0, 1080, 1).is_err());
    assert!(compute_aliased_linear_planar_layout(1921, 1080, 1).is_err());
    assert!(compute_aliased_linear_planar_layout(1920, 1080, 3).is_err());
}

#[test]
fn planar_format_table_helpers_and_candidate_modifiers() {
    assert!(is_planar_capture_fourcc(DRM_FORMAT_NV12));
    assert!(is_planar_capture_fourcc(DRM_FORMAT_P010));
    assert!(!is_planar_capture_fourcc(DRM_FORMAT_ARGB8888));
    assert!(fourcc_to_client_format(DRM_FORMAT_NV12).is_none());
    assert!(fourcc_to_client_format(DRM_FORMAT_P010).is_none());
    assert!(fourcc_to_planar_capture_format(DRM_FORMAT_NV12, P010StorageKind::Uint16).is_some());
    assert_eq!(
        planar_capture_plane_dimensions(65, 33),
        ((65, 33), (33, 17))
    );

    let tiled_2 = vk::DrmFormatModifierPropertiesEXT::default()
        .drm_format_modifier(0x0100_0000_0000_0002)
        .drm_format_modifier_plane_count(2);
    let aux_3 = vk::DrmFormatModifierPropertiesEXT::default()
        .drm_format_modifier(0x0100_0000_0000_0003)
        .drm_format_modifier_plane_count(3);
    let cands = collect_planar_candidate_modifiers(&[tiled_2, aux_3]);
    assert_eq!(cands.len(), 2);
    assert_eq!(cands[0].drm_format_modifier, DRM_FORMAT_MOD_LINEAR);
    assert_eq!(cands[1].drm_format_modifier, 0x0100_0000_0000_0002);
}

#[test]
fn bounded_lru_image_cache_reuses_evicts_and_reimports_on_mismatch() {
    let host = VulkanHostContext::new().expect("init VulkanHostContext");
    let ctx = VulkanCaptureContext::from_host_lazy(&host).expect("init VulkanCaptureContext");
    let (dev, _, _, _, _) = ctx.device_and_queue_for_test();
    let dummy = std::fs::File::open("/dev/null").expect("open /dev/null");
    let plane = [DmabufPlaneDesc {
        fd: dummy.as_fd(),
        offset: 0,
        stride: 256,
    }];
    let desc_64 = ScanoutDmabufDesc {
        width: 64,
        height: 64,
        fourcc: DRM_FORMAT_ARGB8888,
        modifier: DRM_FORMAT_MOD_LINEAR,
        planes: &plane,
    };
    let desc_128 = ScanoutDmabufDesc {
        width: 128,
        ..desc_64
    };

    let mut cache: BoundedLruImageCache<u64> = BoundedLruImageCache::new(2);
    let a = cache
        .get_or_import(1, &desc_64, || {
            Ok(ImportedCaptureImage::null_for_test(
                dev.clone(),
                64,
                64,
                DRM_FORMAT_ARGB8888,
                DRM_FORMAT_MOD_LINEAR,
            ))
        })
        .expect("import 1");
    let a_hit = cache
        .get_or_import(1, &desc_64, || panic!("cache hit must not re-import"))
        .expect("hit 1");
    assert!(Arc::ptr_eq(&a, &a_hit));

    let _b = cache
        .get_or_import(2, &desc_64, || {
            Ok(ImportedCaptureImage::null_for_test(
                dev.clone(),
                64,
                64,
                DRM_FORMAT_ARGB8888,
                DRM_FORMAT_MOD_LINEAR,
            ))
        })
        .expect("import 2");
    // Touch key 1 so key 2 becomes LRU victim.
    let _ = cache
        .get_or_import(1, &desc_64, || panic!("key 1 should stay resident"))
        .expect("touch 1");
    let _c = cache
        .get_or_import(3, &desc_64, || {
            Ok(ImportedCaptureImage::null_for_test(
                dev.clone(),
                64,
                64,
                DRM_FORMAT_ARGB8888,
                DRM_FORMAT_MOD_LINEAR,
            ))
        })
        .expect("import 3");
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.hits_misses_evictions(), (2, 3, 1));
    assert_eq!(cache.evict_keys(&[2]), 0);
    assert_eq!(cache.evict_keys(&[3]), 1);

    // Dimension mismatch re-imports cleanly.
    let resized = cache
        .get_or_import(1, &desc_128, || {
            Ok(ImportedCaptureImage::null_for_test(
                dev.clone(),
                128,
                64,
                DRM_FORMAT_ARGB8888,
                DRM_FORMAT_MOD_LINEAR,
            ))
        })
        .expect("re-import resized");
    assert_eq!(resized.width(), 128);
    assert!(!Arc::ptr_eq(&a, &resized));
    cache.clear();
    assert_eq!(cache.len(), 0);
}
