// SPDX-License-Identifier: MIT

//! Live Vulkan fixtures shared by scanout readback and barrier tests.
use super::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR, ScanoutSlot, VulkanHostContext,
    encode_scanout_acquire, encode_scanout_release, encode_scanout_restore_color_target,
};
use crate::compositor::readback_texture_rgba;
use crate::format_table::fourcc_to_client_format;
use ash::vk;
use std::sync::atomic::AtomicBool;

fn scanout_pass(
    ctx: &VulkanHostContext,
    slot: &ScanoutSlot,
    load: wgpu::LoadOp<wgpu::Color>,
) -> wgpu::CommandBuffer {
    color_pass(
        ctx,
        slot.view(),
        load,
        ("kylver-test-scanout-loopback", "kylver-test-scanout-pass"),
    )
}

fn color_pass(
    ctx: &VulkanHostContext,
    view: &wgpu::TextureView,
    load: wgpu::LoadOp<wgpu::Color>,
    (encoder_label, pass_label): (&str, &str),
) -> wgpu::CommandBuffer {
    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some(encoder_label),
        });
    {
        let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(pass_label),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }
    encoder.finish()
}

pub(super) fn make_live_vulkan_test_scanout_slot(ctx: &VulkanHostContext) -> ScanoutSlot {
    make_live_vulkan_test_scanout_slot_with_sampling(ctx, false)
}

#[expect(
    unsafe_code,
    reason = "extracting a real non-owning vk::Image handle from a wgpu::Texture for live merged scanout+DMA-BUF barrier testing requires unsafe as_hal and raw_handle"
)]
pub(super) fn make_live_vulkan_test_scanout_slot_with_sampling(
    ctx: &VulkanHostContext,
    supports_sampling: bool,
) -> ScanoutSlot {
    let mut usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC;
    if supports_sampling {
        usage |= wgpu::TextureUsages::TEXTURE_BINDING;
    }
    let texture = ctx.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("kylver-test-merged-scanout-slot"),
        size: wgpu::Extent3d {
            width: 8,
            height: 8,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage,
        view_formats: &[],
    });
    // SAFETY: `texture` belongs to `ctx.device()` and lives inside the returned `ScanoutSlot`;
    // we never destroy the underlying HAL texture.
    let hal_tex_guard = unsafe { texture.as_hal::<wgpu_hal::api::Vulkan>() };
    let raw_image = hal_tex_guard
        .as_ref()
        .map(|hal_tex| {
            // SAFETY: `hal_tex` belongs to the live `texture`; we never destroy `vk::Image`.
            unsafe { hal_tex.raw_handle() }
        })
        .unwrap_or(vk::Image::null());
    drop(hal_tex_guard);
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    ScanoutSlot {
        view,
        texture,
        slot_key: 42,
        width: 8,
        height: 8,
        format_info: fourcc_to_client_format(DRM_FORMAT_ABGR8888).expect("ABGR8888 format"),
        modifier: DRM_FORMAT_MOD_LINEAR,
        raw_image,
        supports_sampling,
        supports_copy_src: true,
        swaps_red_blue: false,
        generation: 1,
        contents_defined: AtomicBool::new(false),
    }
}

pub(super) fn assert_rgb(pixels: &[u8], expected: [i16; 3]) {
    for (index, channel) in expected.into_iter().enumerate() {
        assert!((i16::from(pixels[index]) - channel).abs() <= 2);
    }
}

pub(super) fn clear_cpu_target(ctx: &VulkanHostContext, view: &wgpu::TextureView) {
    let clear = wgpu::LoadOp::Clear(wgpu::Color {
        r: 0.25,
        g: 0.50,
        b: 0.75,
        a: 1.0,
    });
    let cmd = color_pass(
        ctx,
        view,
        clear,
        ("kylver-test-cpu-fallback-clear", "kylver-test-clear"),
    );
    let _sub = ctx.queue().submit([cmd]);
}
pub(super) fn render_loopback(
    ctx: &VulkanHostContext,
    slot: &ScanoutSlot,
    width: u32,
    height: u32,
) {
    let acq_cmd = encode_scanout_acquire(ctx, slot);
    let clear = wgpu::LoadOp::Clear(wgpu::Color {
        r: 0.8,
        g: 0.2,
        b: 0.4,
        a: 1.0,
    });
    let mut render_cmds = Vec::with_capacity(2);
    if let Some(cmd) = acq_cmd {
        render_cmds.push(cmd);
    }
    render_cmds.push(scanout_pass(ctx, slot, clear));
    let _sub = ctx.queue().submit(render_cmds);

    if slot.supports_copy_src() {
        let pixels = readback_texture_rgba(ctx, slot.texture(), width, height)
            .expect("readback rendered ScanoutSlot");
        assert_eq!(pixels.len(), (width * height * 4) as usize);
        assert_rgb(&pixels, [204, 51, 102]);
        assert_eq!(pixels[3], 255);

        let restore = encode_scanout_restore_color_target(ctx, slot);
        let release = encode_scanout_release(ctx, slot);
        let cmds: Vec<wgpu::CommandBuffer> = [restore, release].into_iter().flatten().collect();
        if !cmds.is_empty() {
            let rel_sub = ctx.queue().submit(cmds);
            ctx.device()
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(rel_sub),
                    timeout: None,
                })
                .expect("wait for scanout restore and release barrier");
        }
        return;
    }

    if let Some(rel_cmd) = encode_scanout_release(ctx, slot) {
        let rel_sub = ctx.queue().submit([rel_cmd]);
        ctx.device()
            .poll(wgpu::PollType::Wait {
                submission_index: Some(rel_sub),
                timeout: None,
            })
            .expect("wait for scanout release barrier");
    }
}

pub(super) fn merged_clear(ctx: &VulkanHostContext, slot: &ScanoutSlot) -> wgpu::CommandBuffer {
    color_pass(
        ctx,
        slot.view(),
        wgpu::LoadOp::Clear(wgpu::Color::GREEN),
        ("kylver-test-merged-scene", "kylver-test-merged-clear"),
    )
}
