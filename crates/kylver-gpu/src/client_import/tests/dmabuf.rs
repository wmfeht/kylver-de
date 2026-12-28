// SPDX-License-Identifier: MIT

use super::*;
use crate::wgpu;

pub(super) fn reject_invalid_geometry(
    fallback_ctx: &VulkanHostContext,
    cache: &mut DmabufImportCache,
    valid_plane: DmabufPlaneDesc<'_>,
) {
    // Zero width / height.
    let zero_size = ClientDmabufDesc {
        width: 0,
        height: 16,
        fourcc: DRM_FORMAT_ARGB8888,
        modifier: DRM_FORMAT_MOD_LINEAR,
        planes: &[valid_plane],
    };
    assert!(matches!(
        cache.get_or_import(fallback_ctx, ClientBufferId(1), &zero_size),
        Err(GpuError::InvalidDimensions {
            width: 0,
            height: 16
        })
    ));

    // Empty planes.
    let empty_planes = ClientDmabufDesc {
        width: 16,
        height: 16,
        fourcc: DRM_FORMAT_ARGB8888,
        modifier: DRM_FORMAT_MOD_LINEAR,
        planes: &[],
    };
    assert!(matches!(
        cache.get_or_import(fallback_ctx, ClientBufferId(2), &empty_planes),
        Err(GpuError::DmabufImport(_))
    ));

    // Too many planes (> 4).
    let five_planes = [valid_plane; 5];
    let too_many_planes = ClientDmabufDesc {
        width: 16,
        height: 16,
        fourcc: DRM_FORMAT_ARGB8888,
        modifier: DRM_FORMAT_MOD_LINEAR,
        planes: &five_planes,
    };
    assert!(matches!(
        cache.get_or_import(fallback_ctx, ClientBufferId(3), &too_many_planes),
        Err(GpuError::DmabufImport(_))
    ));
}

pub(super) fn reject_invalid_format_and_stride(
    fallback_ctx: &VulkanHostContext,
    cache: &mut DmabufImportCache,
    valid_plane: DmabufPlaneDesc<'_>,
) {
    // Unsupported FourCC.
    let bad_fourcc = ClientDmabufDesc {
        width: 16,
        height: 16,
        fourcc: u32::from_le_bytes(*b"NV12"),
        modifier: DRM_FORMAT_MOD_LINEAR,
        planes: &[valid_plane],
    };
    assert!(matches!(
        cache.get_or_import(fallback_ctx, ClientBufferId(4), &bad_fourcc),
        Err(GpuError::DmabufImport(_))
    ));

    // Zero stride.
    let zero_stride_plane = DmabufPlaneDesc {
        fd: valid_plane.fd,
        offset: 0,
        stride: 0,
    };
    let zero_stride = ClientDmabufDesc {
        width: 16,
        height: 16,
        fourcc: DRM_FORMAT_ABGR8888,
        modifier: DRM_FORMAT_MOD_LINEAR,
        planes: &[zero_stride_plane],
    };
    assert!(matches!(
        cache.get_or_import(fallback_ctx, ClientBufferId(5), &zero_stride),
        Err(GpuError::DmabufImport(_))
    ));

    // Stride smaller than width * bpp for linear modifier.
    let small_stride_plane = DmabufPlaneDesc {
        fd: valid_plane.fd,
        offset: 0,
        stride: 32,
    };
    let small_stride = ClientDmabufDesc {
        width: 16,
        height: 16,
        fourcc: DRM_FORMAT_ABGR8888,
        modifier: DRM_FORMAT_MOD_INVALID,
        planes: &[small_stride_plane],
    };
    assert!(matches!(
        cache.get_or_import(fallback_ctx, ClientBufferId(6), &small_stride),
        Err(GpuError::DmabufImport(_))
    ));
}

pub(super) fn clear_panel(ctx: &VulkanHostContext, target: &DmabufPanelTarget) {
    // Render a deterministic solid color into the exported DMA-BUF target.
    let mut clear_encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("dmabuf-loopback-clear"),
        });
    {
        let _pass = clear_encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("dmabuf-loopback-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target.view(),
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: 0.25,
                        g: 0.50,
                        b: 0.75,
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            occlusion_query_set: None,
            timestamp_writes: None,
            multiview_mask: None,
        });
    }
    let sub = ctx.queue().submit(Some(clear_encoder.finish()));
    ctx.device()
        .poll(wgpu::PollType::Wait {
            submission_index: Some(sub),
            timeout: None,
        })
        .expect("wait for clear submission");
}

pub(super) fn check_loopback_pixels(
    ctx: &VulkanHostContext,
    imported: &ImportedClientTexture,
    width: u32,
    height: u32,
) {
    // Sample the imported DMA-BUF texture through a WGSL shader pass bracketed by live
    // acquire/release queue ownership barriers and verify exact sampled pixels.
    let (pixels, acquired, released) = sample_imported_texture_via_shader(ctx, imported);
    assert!(acquired, "acquire barrier must record on hardware Vulkan");
    assert!(released, "release barrier must record on hardware Vulkan");
    assert_eq!(pixels.len(), (width * height * 4) as usize);
    // Allow ±1 LSB tolerance for 8-bit UNORM rounding of (0.25, 0.50, 0.75, 1.0).
    for px in pixels.as_chunks::<4>().0 {
        assert!(px[0].abs_diff(64) <= 1, "unexpected R={}", px[0]);
        assert!(px[1].abs_diff(128) <= 1, "unexpected G={}", px[1]);
        assert!(px[2].abs_diff(191) <= 1, "unexpected B={}", px[2]);
        assert_eq!(px[3], 255, "unexpected A={}", px[3]);
    }
}

pub(super) fn check_tiled_planes(
    props: &[vk::DrmFormatModifierPropertiesEXT],
    tiled_mod: u64,
    disjoint_mod: u64,
) {
    // The driver expects exactly two planes for this tiled modifier.
    let too_few = validate_drm_modifier_props(tiled_mod, 1, false, props);
    assert!(matches!(too_few, Err(GpuError::DmabufImport(_))));
    let too_many = validate_drm_modifier_props(tiled_mod, 3, false, props);
    assert!(matches!(too_many, Err(GpuError::DmabufImport(_))));

    // Non-disjoint 2-plane tiled succeeds, while disjoint without DISJOINT bit fails.
    assert!(validate_drm_modifier_props(tiled_mod, 2, false, props).is_ok());
    assert!(matches!(
        validate_drm_modifier_props(tiled_mod, 2, true, props),
        Err(GpuError::DmabufImport(_))
    ));

    // Disjoint 2-plane with DISJOINT feature bit succeeds.
    assert!(validate_drm_modifier_props(disjoint_mod, 2, true, props).is_ok());
}

pub(super) fn check_imported_texture(
    imported: &ImportedClientTexture,
    width: u32,
    height: u32,
    exported: &crate::dmabuf_bridge::ExportedDmabuf,
) {
    assert_eq!(imported.width(), width);
    assert_eq!(imported.height(), height);
    assert!(imported.is_dmabuf());
    assert!(imported.raw_image().is_some());
    assert_eq!(imported.format().fourcc, exported.fourcc);
    assert_eq!(
        imported.texture().usage(),
        wgpu::TextureUsages::TEXTURE_BINDING
    );
}

pub(super) fn check_cached_import(
    ctx: &VulkanHostContext,
    cache: &mut DmabufImportCache,
    desc: &ClientDmabufDesc<'_>,
    (buf_id, gen_1): (ClientBufferId, u64),
) {
    // Second lookup for the same ClientBufferId hits the cache without re-importing.
    let gen_2 = cache
        .get_or_import(ctx, buf_id, desc)
        .expect("cached DMA-BUF hit")
        .generation();
    assert_eq!(gen_2, gen_1);
    assert_eq!(cache.len(), 1);
    let evicted = cache.evict(buf_id);
    assert!(evicted);
    assert!(cache.is_empty());
}
