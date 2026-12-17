// SPDX-License-Identifier: MIT

use super::*;

pub(super) fn check_descriptors() {
    let fake_image = vk::Image::null();
    let qf = 3_u32;

    let acquire = foreign_queue_acquire_barrier(fake_image, qf);
    assert_eq!(acquire.src_queue_family_index, vk::QUEUE_FAMILY_FOREIGN_EXT);
    assert_eq!(acquire.dst_queue_family_index, qf);
    assert_eq!(acquire.old_layout, vk::ImageLayout::GENERAL);
    assert_eq!(
        acquire.new_layout,
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
    );
    assert_eq!(acquire.src_access_mask, vk::AccessFlags::empty());
    assert_eq!(acquire.dst_access_mask, vk::AccessFlags::SHADER_READ);

    let release = foreign_queue_release_barrier(fake_image, qf);
    assert_eq!(release.src_queue_family_index, qf);
    assert_eq!(release.dst_queue_family_index, vk::QUEUE_FAMILY_FOREIGN_EXT);
    assert_eq!(
        release.old_layout,
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
    );
    assert_eq!(release.new_layout, vk::ImageLayout::GENERAL);
    assert_eq!(release.src_access_mask, vk::AccessFlags::SHADER_READ);
    assert_eq!(release.dst_access_mask, vk::AccessFlags::empty());

    // Fallback to VK_QUEUE_FAMILY_EXTERNAL (Vulkan 1.1+ without VK_EXT_queue_family_foreign).
    let ext_acq = build_external_queue_acquire_barrier(fake_image, vk::QUEUE_FAMILY_EXTERNAL, qf);
    assert_eq!(ext_acq.src_queue_family_index, vk::QUEUE_FAMILY_EXTERNAL);
    assert_eq!(ext_acq.dst_queue_family_index, qf);
    let ext_rel = build_external_queue_release_barrier(fake_image, vk::QUEUE_FAMILY_EXTERNAL, qf);
    assert_eq!(ext_rel.src_queue_family_index, qf);
    assert_eq!(ext_rel.dst_queue_family_index, vk::QUEUE_FAMILY_EXTERNAL);

    // Fallback to VK_QUEUE_FAMILY_IGNORED must set BOTH src and dst to QUEUE_FAMILY_IGNORED.
    let ign_acq = build_external_queue_acquire_barrier(fake_image, vk::QUEUE_FAMILY_IGNORED, qf);
    assert_eq!(ign_acq.src_queue_family_index, vk::QUEUE_FAMILY_IGNORED);
    assert_eq!(ign_acq.dst_queue_family_index, vk::QUEUE_FAMILY_IGNORED);
    let ign_rel = build_external_queue_release_barrier(fake_image, vk::QUEUE_FAMILY_IGNORED, qf);
    assert_eq!(ign_rel.src_queue_family_index, vk::QUEUE_FAMILY_IGNORED);
    assert_eq!(ign_rel.dst_queue_family_index, vk::QUEUE_FAMILY_IGNORED);
}

pub(super) fn check_live_barriers(
    ctx: &VulkanHostContext,
    tex_a: &ImportedClientTexture,
    tex_b: &ImportedClientTexture,
) {
    let (sampled, acquired, released) = sample_imported_texture_via_shader(ctx, tex_a);
    assert!(acquired, "acquire barrier must record on live Vulkan");
    assert!(released, "release barrier must record on live Vulkan");
    assert_eq!(
        sampled,
        vec![0x80_u8; 4 * 4 * 4],
        "WGSL pass bracketed by acquire/release barriers must sample exact pixels"
    );

    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("live-barrier-dedup"),
        });
    assert!(record_foreign_queue_acquire(
        ctx,
        &mut encoder,
        &[tex_a, tex_a, tex_b]
    ));
    assert!(record_foreign_queue_release(
        ctx,
        &mut encoder,
        &[tex_a, tex_a, tex_b]
    ));
    let sub = ctx.queue().submit(Some(encoder.finish()));
    ctx.device()
        .poll(wgpu::PollType::Wait {
            submission_index: Some(sub),
            timeout: None,
        })
        .expect("poll live barrier submission");
}

/// Creates a synthetic test `ImportedClientTexture` wrapping a real Vulkan `wgpu::Texture` and
/// exposing its live `vk::Image` handle so `llvmpipe` CI can exercise `CommandEncoder::as_hal_mut`
/// and batched barrier recording/deduplication end-to-end.
#[expect(
    unsafe_code,
    reason = "extracting a real non-owning vk::Image handle from a wgpu::Texture for live Vulkan barrier testing requires unsafe as_hal and raw_handle"
)]
pub(crate) fn make_live_vulkan_test_dmabuf_tex(
    ctx: &VulkanHostContext,
    generation: u64,
) -> ImportedClientTexture {
    let texture = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("kylver-test-vk-barrier-tex"),
        size: wgpu::Extent3d {
            width: 4,
            height: 4,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    // Initialize texture contents so its layout starts in a valid Vulkan state on llvmpipe.
    ctx.queue().write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &[0x80_u8; 4 * 4 * 4],
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(16),
            rows_per_image: None,
        },
        wgpu::Extent3d {
            width: 4,
            height: 4,
            depth_or_array_layers: 1,
        },
    );

    // SAFETY: `texture` was created on `ctx.device()` and stays alive inside the returned
    // `ImportedClientTexture`; we never manually destroy the HAL texture.
    let hal_tex_guard = unsafe { texture.as_hal::<wgpu_hal::api::Vulkan>() };
    let raw_image = hal_tex_guard.as_ref().map(|hal_tex| {
        // SAFETY: `hal_tex` belongs to the live `texture`; we never manually destroy the
        // returned `vk::Image`.
        unsafe { hal_tex.raw_handle() }
    });
    drop(hal_tex_guard);
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    ImportedClientTexture {
        view,
        texture,
        width: 4,
        height: 4,
        format: fourcc_to_client_format(DRM_FORMAT_ABGR8888).expect("ABGR8888 format"),
        is_dmabuf: true,
        raw_image,
        generation,
        upload_revision: 1,
    }
}
