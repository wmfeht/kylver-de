// SPDX-License-Identifier: MIT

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
    raw_image: vk::Image,
) -> Option<wgpu::CommandBuffer> {
    encode_render_staging_barrier(ctx, raw_image, false)
}

#[must_use]
pub fn encode_staging_release_on_render(
    ctx: &VulkanHostContext,
    raw_image: vk::Image,
) -> Option<wgpu::CommandBuffer> {
    encode_render_staging_barrier(ctx, raw_image, true)
}

#[expect(
    unsafe_code,
    reason = "recording foreign-queue staging barrier into a wgpu CommandEncoder requires unsafe as_hal_mut and vkCmdPipelineBarrier"
)]
fn encode_render_staging_barrier(
    ctx: &VulkanHostContext,
    raw_image: vk::Image,
    is_release: bool,
) -> Option<wgpu::CommandBuffer> {
    if ctx.gpu_lost() || raw_image == vk::Image::null() {
        return None;
    }
    let interop = ctx.interop()?;
    let local_qf = interop.queue_family_index();
    let external_qf = resolve_external_queue_family(
        ctx.capabilities().supports_queue_family_foreign,
        ctx.capabilities().supports_dmabuf_export,
    );
    let (barrier, src_stage, dst_stage, label) = if is_release {
        (
            staging_release_barrier_on_render(raw_image, local_qf, external_qf),
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            vk::PipelineStageFlags::BOTTOM_OF_PIPE,
            "kylver-cross-gpu-staging-release",
        )
    } else {
        (
            staging_acquire_barrier_on_render(raw_image, external_qf, local_qf),
            vk::PipelineStageFlags::TOP_OF_PIPE,
            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            "kylver-cross-gpu-staging-acquire",
        )
    };
    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) });
    let record = |hal_enc: Option<&mut wgpu_hal::vulkan::CommandEncoder>| -> bool {
        let Some(hal_enc) = hal_enc else {
            return false;
        };
        // SAFETY: `hal_enc` is open in recording state; we never destroy the command buffer.
        let cmd_buf = unsafe { hal_enc.raw_handle() };
        if cmd_buf == vk::CommandBuffer::null() {
            return false;
        }
        // SAFETY: `cmd_buf` is live on `interop.device()` and `raw_image` stays alive for borrow.
        unsafe {
            interop.device().cmd_pipeline_barrier(
                cmd_buf,
                src_stage,
                dst_stage,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                std::slice::from_ref(&barrier),
            );
        }
        true
    };
    // SAFETY: `encoder` belongs to `ctx.device()` and is open for recording.
    let recorded = unsafe { encoder.as_hal_mut::<wgpu_hal::api::Vulkan, _, _>(record) };
    recorded.then(|| encoder.finish())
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
