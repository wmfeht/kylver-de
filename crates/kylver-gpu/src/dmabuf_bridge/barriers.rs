// SPDX-License-Identifier: MIT

use super::{CaptureTargetAccessMode, ImportedCaptureTarget, VulkanHostContext, vk};

/// Builds a `VkImageMemoryBarrier` acquiring queue-family ownership of a capture destination
/// `VkImage` from `VK_QUEUE_FAMILY_FOREIGN_EXT` into `queue_family_index` and transitioning its
/// layout from `UNDEFINED` to either `TRANSFER_DST_OPTIMAL` (`for_copy_dst == true`) or
/// `COLOR_ATTACHMENT_OPTIMAL` (`for_copy_dst == false`).
pub fn capture_dst_acquire_barrier(
    image: vk::Image,
    queue_family_index: u32,
    for_copy_dst: bool,
) -> vk::ImageMemoryBarrier<'static> {
    CaptureBarrier::foreign(queue_family_index, for_copy_dst).acquire(image)
}

/// Builds a `VkImageMemoryBarrier` releasing queue-family ownership of a capture destination
/// `VkImage` from `queue_family_index` back to `VK_QUEUE_FAMILY_FOREIGN_EXT` and transitioning its
/// layout from either `TRANSFER_DST_OPTIMAL` (`from_copy_dst == true`) or
/// `COLOR_ATTACHMENT_OPTIMAL` (`from_copy_dst == false`) to `GENERAL` for client DMA-BUF reading.
pub fn capture_dst_release_barrier(
    image: vk::Image,
    queue_family_index: u32,
    from_copy_dst: bool,
) -> vk::ImageMemoryBarrier<'static> {
    CaptureBarrier::foreign(queue_family_index, from_copy_dst).release(image)
}

struct CaptureBarrier {
    external: u32,
    local: u32,
    access: vk::AccessFlags,
    layout: vk::ImageLayout,
    stage: vk::PipelineStageFlags,
}

impl CaptureBarrier {
    fn foreign(local: u32, copy_dst: bool) -> Self {
        Self::new(vk::QUEUE_FAMILY_FOREIGN_EXT, local, copy_dst)
    }

    fn new(external: u32, local: u32, for_copy_dst: bool) -> Self {
        let local = if external == vk::QUEUE_FAMILY_IGNORED {
            external
        } else {
            local
        };
        let (access, layout, stage) = if for_copy_dst {
            (
                vk::AccessFlags::TRANSFER_WRITE,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::PipelineStageFlags::TRANSFER,
            )
        } else {
            (
                vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            )
        };
        Self {
            external,
            local,
            access,
            layout,
            stage,
        }
    }

    fn base(image: vk::Image) -> vk::ImageMemoryBarrier<'static> {
        vk::ImageMemoryBarrier::default()
            .image(image)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: 1,
            })
    }

    fn acquire(&self, image: vk::Image) -> vk::ImageMemoryBarrier<'static> {
        Self::base(image)
            .src_access_mask(vk::AccessFlags::empty())
            .dst_access_mask(self.access)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(self.layout)
            .src_queue_family_index(self.external)
            .dst_queue_family_index(self.local)
    }

    fn release(&self, image: vk::Image) -> vk::ImageMemoryBarrier<'static> {
        Self::base(image)
            .src_access_mask(self.access)
            .dst_access_mask(vk::AccessFlags::empty())
            .old_layout(self.layout)
            .new_layout(vk::ImageLayout::GENERAL)
            .src_queue_family_index(self.local)
            .dst_queue_family_index(self.external)
    }
}

fn select_capture_external_queue_family(ctx: &VulkanHostContext) -> u32 {
    if ctx.supports_dmabuf_export() {
        if ctx.capabilities().supports_queue_family_foreign {
            vk::QUEUE_FAMILY_FOREIGN_EXT
        } else {
            vk::QUEUE_FAMILY_EXTERNAL
        }
    } else {
        vk::QUEUE_FAMILY_IGNORED
    }
}

/// Encodes a standalone `wgpu::CommandBuffer` containing the foreign-queue acquire barrier for
/// `target`, ready to submit immediately before the capture copy or blit pass.
#[must_use]
pub(crate) fn encode_capture_target_acquire(
    ctx: &VulkanHostContext,
    target: &ImportedCaptureTarget,
) -> Option<wgpu::CommandBuffer> {
    encode_capture_barrier(ctx, target, Transfer::Acquire)
}

/// Encodes a standalone `wgpu::CommandBuffer` containing the foreign-queue release barrier for
/// `target`, ready to submit immediately after the capture copy or blit pass.
#[must_use]
pub(crate) fn encode_capture_target_release(
    ctx: &VulkanHostContext,
    target: &ImportedCaptureTarget,
) -> Option<wgpu::CommandBuffer> {
    encode_capture_barrier(ctx, target, Transfer::Release)
}

enum Transfer {
    Acquire,
    Release,
}

#[expect(
    unsafe_code,
    reason = "recording a capture destination barrier into a wgpu CommandEncoder requires unsafe as_hal_mut, raw_handle, and vkCmdPipelineBarrier"
)]
fn encode_capture_barrier(
    ctx: &VulkanHostContext,
    target: &ImportedCaptureTarget,
    transfer: Transfer,
) -> Option<wgpu::CommandBuffer> {
    if ctx.gpu_lost() || target.raw_image == vk::Image::null() {
        return None;
    }
    let interop = ctx.interop()?;
    let for_copy_dst = matches!(target.access_mode, CaptureTargetAccessMode::CopyDst);
    let external_qf = select_capture_external_queue_family(ctx);
    let local_qf = interop.queue_family_index();
    let sync = CaptureBarrier::new(external_qf, local_qf, for_copy_dst);
    let (barrier, src_stage, dst_stage, label) = match transfer {
        Transfer::Acquire => (
            [sync.acquire(target.raw_image)],
            vk::PipelineStageFlags::TOP_OF_PIPE,
            sync.stage,
            "kylver-capture-dst-acquire-barrier",
        ),
        Transfer::Release => (
            [sync.release(target.raw_image)],
            sync.stage,
            vk::PipelineStageFlags::BOTTOM_OF_PIPE,
            "kylver-capture-dst-release-barrier",
        ),
    };
    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some(label) });

    let record = |hal_enc: Option<&mut wgpu_hal::vulkan::CommandEncoder>| -> bool {
        let Some(hal_enc) = hal_enc else {
            return false;
        };
        // SAFETY: `hal_enc` is open in recording state via `wgpu-core`'s `as_hal_mut`; we never
        // manually destroy the returned command buffer.
        let cmd_buf = unsafe { hal_enc.raw_handle() };
        if cmd_buf == vk::CommandBuffer::null() {
            return false;
        }
        // SAFETY: `cmd_buf` is a live recording command buffer on `interop.device()`,
        // `external_qf` was selected against `ctx.capabilities()`, and `target.raw_image` is alive
        // for the duration of this borrow.
        unsafe {
            interop.device().cmd_pipeline_barrier(
                cmd_buf,
                src_stage,
                dst_stage,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &barrier,
            );
        }
        true
    };

    // SAFETY: `encoder` was created on `ctx.device()` and is open for recording. `record` does not
    // destroy or reset the underlying Vulkan command encoder or command buffer.
    let recorded = unsafe { encoder.as_hal_mut::<wgpu_hal::api::Vulkan, _, _>(record) };
    recorded.then(|| encoder.finish())
}
