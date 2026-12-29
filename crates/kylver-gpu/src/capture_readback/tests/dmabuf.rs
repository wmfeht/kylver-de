// SPDX-License-Identifier: MIT

use super::super::validate_capture_dmabuf_desc;
use super::{CaptureCropRect, GpuError};
use crate::wgpu;

pub(super) fn assert_capture_strides(
    dummy_file: &std::fs::File,
    crop: CaptureCropRect,
    valid: &crate::scanout_target::ScanoutDmabufDesc<'_>,
) {
    use crate::client_import::DmabufPlaneDesc;
    use crate::dmabuf_bridge::{DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR};
    use crate::format_table::DRM_FORMAT_XRGB8888;
    use crate::scanout_target::ScanoutDmabufDesc;
    use std::os::fd::AsFd;
    // Linear stride smaller than width * 4 rejected.
    let short_stride_plane = [DmabufPlaneDesc {
        fd: dummy_file.as_fd(),
        offset: 0,
        stride: 64 * 4 - 4,
    }];
    for modifier in [DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_MOD_INVALID] {
        let short_stride = ScanoutDmabufDesc {
            modifier,
            planes: &short_stride_plane,
            ..*valid
        };
        assert!(matches!(
            validate_capture_dmabuf_desc(&short_stride, crop, 4096),
            Err(GpuError::DmabufImport(_))
        ));
    }

    // Non-linear tiled modifier allows driver-defined stride > 0.
    let tiled_plane = [DmabufPlaneDesc {
        fd: dummy_file.as_fd(),
        offset: 0,
        stride: 128,
    }];
    let tiled = ScanoutDmabufDesc {
        fourcc: DRM_FORMAT_XRGB8888,
        modifier: 0x0100_0000_0000_0001,
        planes: &tiled_plane,
        ..*valid
    };
    assert!(validate_capture_dmabuf_desc(&tiled, crop, 4096).is_ok());
}

pub(super) fn assert_modifier_support() {
    use crate::dmabuf_bridge::{
        CaptureModifierCaps, DRM_FORMAT_MOD_LINEAR, validate_capture_modifier_props,
    };
    use ash::vk;
    let tiled = 0x0100_0000_0000_0009_u64;
    let props = [
        vk::DrmFormatModifierPropertiesEXT::default()
            .drm_format_modifier(DRM_FORMAT_MOD_LINEAR)
            .drm_format_modifier_plane_count(1)
            .drm_format_modifier_tiling_features(
                vk::FormatFeatureFlags::COLOR_ATTACHMENT | vk::FormatFeatureFlags::TRANSFER_DST,
            ),
        vk::DrmFormatModifierPropertiesEXT::default()
            .drm_format_modifier(tiled)
            .drm_format_modifier_plane_count(2)
            .drm_format_modifier_tiling_features(vk::FormatFeatureFlags::COLOR_ATTACHMENT),
        vk::DrmFormatModifierPropertiesEXT::default()
            .drm_format_modifier(0xDEAD_BEEF)
            .drm_format_modifier_plane_count(1)
            .drm_format_modifier_tiling_features(vk::FormatFeatureFlags::SAMPLED_IMAGE),
    ];

    assert_eq!(
        validate_capture_modifier_props(DRM_FORMAT_MOD_LINEAR, 1, false, &props)
            .expect("linear modifier valid"),
        CaptureModifierCaps {
            supports_color_attachment: true,
            supports_transfer_dst: true,
        }
    );
    assert_eq!(
        validate_capture_modifier_props(tiled, 2, false, &props)
            .expect("non-disjoint 2-plane tiled modifier valid"),
        CaptureModifierCaps {
            supports_color_attachment: true,
            supports_transfer_dst: false,
        }
    );
    assert_rejected_modifiers(tiled, &props);
}

fn assert_rejected_modifiers(tiled: u64, props: &[ash::vk::DrmFormatModifierPropertiesEXT]) {
    use crate::dmabuf_bridge::validate_capture_modifier_props;
    // Missing DISJOINT bit must fail when disjoint planes requested.
    assert!(matches!(
        validate_capture_modifier_props(tiled, 2, true, props),
        Err(GpuError::DmabufImport(_))
    ));
    // Wrong plane count must fail.
    assert!(matches!(
        validate_capture_modifier_props(tiled, 1, false, props),
        Err(GpuError::DmabufImport(_))
    ));
    // Sampled-only modifier without COLOR_ATTACHMENT or TRANSFER_DST must fail.
    assert!(matches!(
        validate_capture_modifier_props(0xDEAD_BEEF, 1, false, props),
        Err(GpuError::DmabufImport(_))
    ));
    // Unknown modifier must fail.
    assert!(matches!(
        validate_capture_modifier_props(0x1234, 1, false, props),
        Err(GpuError::DmabufImport(_))
    ));
}

pub(super) fn assert_copy_barriers(fake_img: ash::vk::Image) {
    use crate::dmabuf_bridge::{
        CaptureTargetContents, capture_dst_acquire_barrier,
        capture_dst_acquire_barrier_with_contents, capture_dst_release_barrier,
    };
    use ash::vk;
    let acq_copy = capture_dst_acquire_barrier(fake_img, 3, true);
    assert_eq!(
        acq_copy.src_queue_family_index,
        vk::QUEUE_FAMILY_FOREIGN_EXT
    );
    assert_eq!(acq_copy.dst_queue_family_index, 3);
    assert_eq!(acq_copy.old_layout, vk::ImageLayout::UNDEFINED);
    assert_eq!(acq_copy.new_layout, vk::ImageLayout::TRANSFER_DST_OPTIMAL);

    let acq_copy_keep = capture_dst_acquire_barrier_with_contents(
        fake_img,
        3,
        true,
        CaptureTargetContents::Preserve,
    );
    assert_eq!(acq_copy_keep.old_layout, vk::ImageLayout::GENERAL);
    assert_eq!(
        acq_copy_keep.new_layout,
        vk::ImageLayout::TRANSFER_DST_OPTIMAL
    );
    let acq_att_keep = capture_dst_acquire_barrier_with_contents(
        fake_img,
        3,
        false,
        CaptureTargetContents::Preserve,
    );
    assert_eq!(acq_att_keep.old_layout, vk::ImageLayout::GENERAL);
    assert_eq!(
        acq_att_keep.new_layout,
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    );
    assert_eq!(
        acq_att_keep.dst_access_mask,
        vk::AccessFlags::COLOR_ATTACHMENT_READ | vk::AccessFlags::COLOR_ATTACHMENT_WRITE
    );

    let rel_copy = capture_dst_release_barrier(fake_img, 3, true);
    assert_eq!(rel_copy.src_queue_family_index, 3);
    assert_eq!(
        rel_copy.dst_queue_family_index,
        vk::QUEUE_FAMILY_FOREIGN_EXT
    );
    assert_eq!(rel_copy.old_layout, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
    assert_eq!(rel_copy.new_layout, vk::ImageLayout::GENERAL);
}

pub(super) fn probed_modifiers(tiled: u64) -> Vec<crate::device::DrmFormatModifier> {
    use crate::device::DrmFormatModifier;
    use crate::dmabuf_bridge::{DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR};
    use crate::format_table::{DRM_FORMAT_ARGB2101010, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888};

    let sample_only = 0x0100_0000_0000_0002_u64;
    let probe = |fourcc, modifier, sampleable, renderable| DrmFormatModifier {
        fourcc,
        modifier,
        sampleable,
        renderable,
    };
    vec![
        probe(DRM_FORMAT_XBGR8888, tiled, true, true),
        probe(DRM_FORMAT_ARGB8888, tiled, true, true),
        // Duplicate tiled entry must be deduplicated.
        probe(DRM_FORMAT_ARGB8888, tiled, false, true),
        // Non-renderable entry must be omitted.
        probe(DRM_FORMAT_ARGB8888, sample_only, true, false),
        // Linear must be placed first for ARGB8888.
        probe(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR, true, true),
        // 10-bit format must be excluded from 8-bit capture blit list.
        probe(DRM_FORMAT_ARGB2101010, DRM_FORMAT_MOD_LINEAR, true, true),
        probe(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR, false, true),
        probe(DRM_FORMAT_ABGR8888, sample_only, true, false),
    ]
}

pub(super) fn assert_invalid_descriptors(
    valid: &crate::scanout_target::ScanoutDmabufDesc<'_>,
    crop: CaptureCropRect,
) {
    use crate::format_table::DRM_FORMAT_ARGB2101010;
    use crate::scanout_target::ScanoutDmabufDesc;
    // Crop mismatch rejected.
    let wrong_dims = ScanoutDmabufDesc {
        width: 32,
        ..*valid
    };
    assert!(matches!(
        validate_capture_dmabuf_desc(&wrong_dims, crop, 4096),
        Err(GpuError::InvalidDimensions { .. })
    ));

    // Exceeding max_texture_dimension_2d rejected.
    assert!(matches!(
        validate_capture_dmabuf_desc(valid, crop, 32),
        Err(GpuError::InvalidDimensions { .. })
    ));

    // 10-bit FourCC rejected for 8-bit capture blitter.
    let ten_bit = ScanoutDmabufDesc {
        fourcc: DRM_FORMAT_ARGB2101010,
        ..*valid
    };
    assert!(matches!(
        validate_capture_dmabuf_desc(&ten_bit, crop, 4096),
        Err(GpuError::DmabufImport(_))
    ));

    // Empty planes rejected.
    let empty_planes = ScanoutDmabufDesc {
        planes: &[],
        ..*valid
    };
    assert!(matches!(
        validate_capture_dmabuf_desc(&empty_planes, crop, 4096),
        Err(GpuError::DmabufImport(_))
    ));
}

pub(super) fn assert_plan_usage_limits(
    both_src: wgpu::TextureUsages,
    argb: crate::format_table::ClientFormatInfo,
    xrgb: crate::format_table::ClientFormatInfo,
) {
    // Missing COPY_DST falls back cleanly to ShaderBlit when RENDER_ATTACHMENT is supported.
    let render_only = super::super::select_capture_blit_plan(
        wgpu::TextureFormat::Bgra8Unorm,
        both_src,
        argb,
        false,
        true,
    )
    .expect("render-only fallback");
    assert_eq!(
        render_only.strategy,
        super::super::CaptureBlitStrategy::ShaderBlit
    );

    // Missing TEXTURE_BINDING when ShaderBlit is required returns clean error.
    assert!(matches!(
        super::super::select_capture_blit_plan(
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureUsages::COPY_SRC,
            xrgb,
            true,
            true,
        ),
        Err(GpuError::DmabufImport(_))
    ));
}

pub(super) fn headless_source(headless: &crate::device::VulkanHostContext) -> wgpu::Texture {
    headless.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("test-src"),
        size: wgpu::Extent3d {
            width: 32,
            height: 24,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    })
}
