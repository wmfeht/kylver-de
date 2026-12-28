// SPDX-License-Identifier: MIT

use crate::wgpu;
use ash::vk;

use crate::device::VulkanHostContext;

fn color_range() -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: 0,
        level_count: 1,
        base_array_layer: 0,
        layer_count: 1,
    }
}

#[must_use]
pub const fn resolve_external_queue_family(
    supports_queue_family_foreign: bool,
    supports_external_memory: bool,
) -> u32 {
    if supports_queue_family_foreign {
        vk::QUEUE_FAMILY_FOREIGN_EXT
    } else if supports_external_memory {
        vk::QUEUE_FAMILY_EXTERNAL
    } else {
        vk::QUEUE_FAMILY_IGNORED
    }
}

#[derive(Debug, Clone, Copy)]
pub struct QueueFamilyPair {
    pub external: u32,
    pub local: u32,
}

impl QueueFamilyPair {
    const fn normalized(self) -> (u32, u32) {
        if self.external == vk::QUEUE_FAMILY_IGNORED {
            (vk::QUEUE_FAMILY_IGNORED, vk::QUEUE_FAMILY_IGNORED)
        } else {
            (self.external, self.local)
        }
    }
}

pub fn staging_acquire_barrier_on_render(
    image: vk::Image,
    external_qf: u32,
    local_qf: u32,
) -> vk::ImageMemoryBarrier<'static> {
    let pair = QueueFamilyPair {
        external: external_qf,
        local: local_qf,
    };
    let (ext, local) = pair.normalized();
    image_barrier(
        image,
        (
            vk::ImageLayout::UNDEFINED,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        ),
        (
            vk::AccessFlags::empty(),
            vk::AccessFlags::COLOR_ATTACHMENT_READ | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
        ),
        (ext, local),
    )
}

pub fn staging_release_barrier_on_render(
    image: vk::Image,
    local_qf: u32,
    external_qf: u32,
) -> vk::ImageMemoryBarrier<'static> {
    render_release_barrier(
        image,
        QueueFamilyPair {
            external: external_qf,
            local: local_qf,
        },
    )
}

fn render_release_barrier(
    image: vk::Image,
    pair: QueueFamilyPair,
) -> vk::ImageMemoryBarrier<'static> {
    let (ext, local) = pair.normalized();
    image_barrier(
        image,
        (
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            vk::ImageLayout::GENERAL,
        ),
        (
            vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
            vk::AccessFlags::empty(),
        ),
        (local, ext),
    )
}

#[must_use]
pub fn encode_staging_acquire_on_render(
    ctx: &VulkanHostContext,
    texture: &wgpu::Texture,
) -> Option<wgpu::CommandBuffer> {
    encode_render_staging_barrier(ctx, texture, false)
}

#[must_use]
pub fn encode_staging_release_on_render(
    ctx: &VulkanHostContext,
    texture: &wgpu::Texture,
) -> Option<wgpu::CommandBuffer> {
    encode_render_staging_barrier(ctx, texture, true)
}

#[expect(
    unsafe_code,
    reason = "recording tracked foreign-queue staging barrier into Rune's CommandEncoder requires unsafe FFI"
)]
fn encode_render_staging_barrier(
    ctx: &VulkanHostContext,
    texture: &wgpu::Texture,
    is_release: bool,
) -> Option<wgpu::CommandBuffer> {
    if ctx.gpu_lost() || ctx.interop().is_none() {
        return None;
    }
    let external_qf = crate::device::external_image::resolve_external_queue_family(ctx);
    let (op, label) = if is_release {
        (
            wgpu::ExternalBarrierOp::Release {
                dst_queue: external_qf,
                new_layout: vk::ImageLayout::GENERAL.as_raw() as u32,
            },
            "kylver-cross-gpu-staging-release",
        )
    } else {
        (
            wgpu::ExternalBarrierOp::Acquire {
                src_queue: external_qf,
                old_layout: vk::ImageLayout::UNDEFINED.as_raw() as u32,
                new_layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL.as_raw() as u32,
                dst_stage: vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT.as_raw(),
                dst_access: (vk::AccessFlags::COLOR_ATTACHMENT_READ
                    | vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                    .as_raw(),
            },
            "kylver-cross-gpu-staging-acquire",
        )
    };
    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) });
    // SAFETY: `texture` is an imported external staging texture on `ctx.device()` and `op` matches
    // its cross-GPU ownership state.
    unsafe {
        encoder.record_external_image_barrier(texture, op);
    }
    Some(encoder.finish())
}

#[derive(Debug, Clone, Copy)]
pub struct CopyBarrierTargets {
    pub src_image: vk::Image,
    pub dst_image: vk::Image,
    pub dst_initialized: bool,
}

#[derive(Debug)]
pub struct SlotCopyBarrierPlan {
    pub src_acquire: vk::ImageMemoryBarrier<'static>,
    pub dst_acquire: vk::ImageMemoryBarrier<'static>,
    pub src_release: vk::ImageMemoryBarrier<'static>,
    pub dst_release: vk::ImageMemoryBarrier<'static>,
}

fn image_barrier(
    image: vk::Image,
    layouts: (vk::ImageLayout, vk::ImageLayout),
    access: (vk::AccessFlags, vk::AccessFlags),
    queues: (u32, u32),
) -> vk::ImageMemoryBarrier<'static> {
    vk::ImageMemoryBarrier::default()
        .image(image)
        .subresource_range(color_range())
        .old_layout(layouts.0)
        .new_layout(layouts.1)
        .src_access_mask(access.0)
        .dst_access_mask(access.1)
        .src_queue_family_index(queues.0)
        .dst_queue_family_index(queues.1)
}

impl SlotCopyBarrierPlan {
    #[must_use]
    pub fn build(targets: CopyBarrierTargets, external_qf: u32, local_qf: u32) -> Self {
        let (ext, local) = if external_qf == vk::QUEUE_FAMILY_IGNORED {
            (vk::QUEUE_FAMILY_IGNORED, vk::QUEUE_FAMILY_IGNORED)
        } else {
            (external_qf, local_qf)
        };
        // Incremental updates MUST preserve tiled/compressed contents via GENERAL -> TRANSFER_DST.
        let dst_old = if targets.dst_initialized {
            vk::ImageLayout::GENERAL
        } else {
            vk::ImageLayout::UNDEFINED
        };
        Self {
            src_acquire: image_barrier(
                targets.src_image,
                (
                    vk::ImageLayout::GENERAL,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                ),
                (vk::AccessFlags::empty(), vk::AccessFlags::TRANSFER_READ),
                (ext, local),
            ),
            dst_acquire: image_barrier(
                targets.dst_image,
                (dst_old, vk::ImageLayout::TRANSFER_DST_OPTIMAL),
                (vk::AccessFlags::empty(), vk::AccessFlags::TRANSFER_WRITE),
                (ext, local),
            ),
            src_release: image_barrier(
                targets.src_image,
                (
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    vk::ImageLayout::GENERAL,
                ),
                (vk::AccessFlags::TRANSFER_READ, vk::AccessFlags::empty()),
                (local, ext),
            ),
            dst_release: image_barrier(
                targets.dst_image,
                (
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    vk::ImageLayout::GENERAL,
                ),
                (vk::AccessFlags::TRANSFER_WRITE, vk::AccessFlags::empty()),
                (local, ext),
            ),
        }
    }
}
